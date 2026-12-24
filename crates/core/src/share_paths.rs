//! Keeps this computer's files out of a shared document, or tells the user.
//!
//! Agents write briefs and plans in Markdown, with pictures and links that lead
//! to files on the computer they work on. [`Names::without_local_files`] writes
//! those as words, but for the pictures sent with it. Everything else is sent
//! as it is written, so [`Names::paths_in`] reads the exact text that is about
//! to be sent, in any format, and lists each path left in it that says
//! something about its user, for them to decide on.

use std::{collections::BTreeSet, ops::Range, path::Path, sync::LazyLock};

use pulldown_cmark::{CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;

use crate::{
    app::Core,
    briefs::decode_html_entities,
    markdown_images::{image_dest, normalize_local_image_ref},
};

/// A picture the document shows from a file on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalImage {
    /// The file, as the document names it.
    pub(crate) path: String,
    /// The file's name, without the folders it is in.
    pub(crate) name: String,
    /// The description written for it, which a reader sees in its place.
    pub(crate) alt: String,
}

enum Edit {
    Words(&'static str),
    Picture(LocalImage),
}

/// What says whose computer this is, besides the folders every system has.
#[derive(Clone, Debug, Default)]
pub(crate) struct Names {
    /// The home folder.
    pub(crate) home: Option<String>,
    /// The user's name, this computer's, and those of the computers linked to it.
    pub(crate) names: Vec<String>,
}

/// Stands for a space written `%20`, which does not end a path.
const ENCODED_SPACE: &str = "\u{e000}";

/// A place on a computer, or an address on the web, which is skipped. Not one
/// inside a relative path, where a word comes before it.
static PLACE: LazyLock<Regex> = LazyLock::new(|| {
    let address = r#"(?: / [^\s"'`<>()\[\]{}|,;?\#]* )? (?: \# [^\s"'`<>()\[\]{}|,;]* )?"#;
    let name = r"[\w.-]+";
    let parts = &*PARTS;
    Regex::new(&format!(
        r#"(?x)
        # Also in Markdown's emphasis, and right after a flag such as `-I`.
        (?: (?: ^ | [^\w./~\\-] ) (?: _{{1,3}} | ~~ )? | (?: ^ | [\s("'`=,] ) -[A-Za-z]+ )
        (?:
            (?<file> (?i:file): (?: [/\\]+ (?: [A-Za-z]:[/\\] | [^\s/\\"'`<>*] ) | [A-Za-z]: ) {parts} )
          | (?<web> (?: [A-Za-z][\w+.-]*:// (?: \[ [\d:A-Fa-f]+ \] | [\w.%@-] ) [\w.%:@-]*
                | // [\w-]+ (?: \.[\w-]+ )+ ) {address} )
          | (?<home> ~ (?: [A-Za-z_][\w.-]* )? [/\\] {PART} {parts} )
          # Not the end of a line written `a:\n`. A shell writes no `\ ` in a name
          # here: that ends a folder, as in `C:\Windows\;C:\Users`.
          | (?<drive> [A-Za-z]: (?: / {PART} {parts}
                | \\ (?: [nrt] {PART} | [{PART}&&[^nrt]] ) {PART}* ) )
          | (?<share> \\{{2}} (?: \\{{2}} )? (?: [\w.-]{{2,}} | [.?] ) \\{{1,2}}
                (?: [A-Za-z]: | [\w.$]{{2,}} ) {PART}* )
          | (?<rooted> (?: (?<host> {name} ): )? /+ {PART} {parts} )
        )"#
    ))
    .expect("a valid pattern")
});

/// A character of a path. A colon ends one too: it separates two, or a line number.
const PART: &str = r#"[^\s"'`<>()\[\]{}|,;:]"#;

/// What a shell writes a backslash before in a name: `Bob\'s\ Mac\ \(2\)`.
const ESCAPED: &str = r"[\x20',()\[\]{};]";

/// Any more of a path, also as a shell writes it.
static PARTS: LazyLock<String> = LazyLock::new(|| format!(r"(?: \\\\ | \\{ESCAPED} | {PART} )*"));

static SHELL_ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\\({ESCAPED})")).expect("a valid pattern"));

/// The spaces a name can hold: also the one that `&nbsp;` is, and the one macOS
/// writes in the names of screenshots.
const SPACE: &str = r"[\x20\u{a0}\u{202f}]";

/// What a path that is listed goes on with after a space: a few words that a
/// folder or a file name ends, as in `Bob's R & D (2)/a.txt`, `Tax Return 2026.pdf`.
/// It never reads into another path, so it takes no sign one can follow.
static MORE: LazyLock<Regex> = LazyLock::new(|| {
    let parts = &*PARTS;
    let word = r"(?: \( [\w\x20.-]* \) | - | [&+\w&&[^_]] (?: [\w.&+-] | '\w )* )";
    Regex::new(&format!(
        r"(?x) ^ (?: '\w [\w\u{{e000}}-]* | \( [\w\x20.-]* \) [\w.-]* )?
            (?: {SPACE}{{1,2}} {word} ){{0,4}}
            (?: [/\\] {parts} | \.[A-Za-z][A-Za-z0-9]{{0,9}}\b )"
    ))
    .expect("a valid pattern")
});

/// How its last name goes on, when no more of it follows: `Client Alpha 2`. A
/// word in small letters is taken for the sentence around it, and one right
/// before a sign such as `:` or `=` for the start of something else.
static LAST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x) ^ (?<name> (?: \x20 (?: [\p{Lu}\p{N}][\w-]* | \(\p{N}+\) ) ){1,4} )
            (?: [\s.,;!?)\]}|<"'`*] | $ )"#,
    )
    .expect("a valid pattern")
});

/// What it could go on with at most, for names such as `Bob's R & D, old (2)/ann`.
/// More than four words with no slash read as a sentence.
static REST: LazyLock<Regex> = LazyLock::new(|| {
    let parts = &*PARTS;
    let letter = r#"[^\s"'`<>|;:/\\]"#;
    // Not one that starts with a dot, as in `./ann`.
    let word = format!(r"{SPACE}+ [{letter}&&[^.]] (?: {letter} | '\w )*");
    Regex::new(&format!(
        r"(?x) ^ (?: {letter} | '\w )* (?: {word} ){{0,4}}
            (?: [/\\] {parts} | \.[A-Za-z][A-Za-z0-9]{{0,9}}\b )"
    ))
    .expect("a valid pattern")
});

/// Folders every system has, which are not taken for someone's name.
const SYSTEM_FOLDERS: &[&str] = &[
    "bin", "dev", "etc", "home", "lib", "local", "opt", "proc", "root", "run", "sbin", "srv",
    "sys", "tmp", "usr", "var",
];

impl Names {
    pub(crate) fn of(core: &Core) -> Self {
        let home = crate::machine::home_dir()
            .map(|home| home.trim_end_matches(['/', '\\']).to_owned())
            .filter(|home| !home.is_empty());
        let user = home
            .as_deref()
            .and_then(|home| home.rsplit(['/', '\\']).next())
            .map(str::to_owned);
        let linked = core.state.peers.all();
        let linked = linked.iter().map(|peer| peer.name.clone());
        let names = std::iter::once(crate::remote_control::host_name())
            .chain(linked)
            .flat_map(|name| {
                // macOS calls "Ann's Mac" `Anns-Mac` on the network.
                let on_network = name.replace(['\'', '\u{2019}'], "").replace(' ', "-");
                [name, on_network]
            })
            .chain(user)
            .filter(|name| !name.is_empty() && !SYSTEM_FOLDERS.contains(&&*name.to_lowercase()))
            .collect();
        Self { home, names }
    }

    /// Each path in `text` that says something about its user or a computer of
    /// theirs, once, as a reader could read it: with HTML and web address
    /// escapes read. A path every computer has, such as `/etc/fstab`, does not.
    pub(crate) fn paths_in(&self, text: &str) -> BTreeSet<String> {
        let text = decode_html_entities(text).replace("%20", ENCODED_SPACE);
        // As some programs write JSON: `"\/home\/ann"`.
        let text = text.replace(r"\/", "/");
        let text = percent_decoded(&text);
        let mut paths = BTreeSet::new();
        let mut at = 0;
        let mut read_to = 0;
        while let Some(found) = PLACE.captures_at(&text, at) {
            // The next one can start where this one ends.
            at = found.get(0).expect("the whole match").end();
            let group = |name| found.name(name).map(|part| part.as_str());
            if let Some(address) = group("web") {
                // An editor's link holds a path: `vscode://file/home/ann/x`.
                if let Some((_, path)) = address.split_once("://file/") {
                    let is_drive = path.starts_with(|c: char| c.is_ascii_alphabetic())
                        && matches!(path.get(1..3), Some(":/" | ":\\"));
                    let slash = usize::from(!is_drive);
                    let path = &address[address.len() - path.len() - slash..];
                    // A line number can follow it.
                    let end = path.match_indices(':').find(|(at, _)| *at > 1);
                    let path = &path[..end.map_or(path.len(), |(at, _)| at)];
                    let is_personal = if is_drive {
                        self.is_personal_drive(path)
                    } else {
                        self.is_personal(path, None)
                    };
                    if is_personal {
                        paths.insert(path.replace(ENCODED_SPACE, " "));
                    }
                }
                continue;
            }
            let kinds = ["rooted", "drive", "file", "home", "share"];
            let path = kinds.into_iter().find_map(group).unwrap_or_default();
            let start = at - path.len();
            // In quotes it goes on to the closing one, whatever it holds. In
            // backticks that can be a whole command, which says less of the path.
            let quote = text[..start].chars().next_back();
            let quoted = quote.filter(|quote| matches!(quote, '"' | '\'' | '`'));
            let closing = quoted.and_then(|quote| {
                let end = at + text[at..].find([quote, '\n'])?;
                text[end..].starts_with(quote).then_some(end)
            });
            let is_personal = |end: usize| match (group("rooted"), group("drive")) {
                (Some(_), _) => self.is_personal(&text[start..end], group("host")),
                (_, Some(_)) => self.is_personal_drive(&text[start..end]),
                _ => true,
            };
            let mut end = closing.filter(|_| quote != Some('`')).unwrap_or(at);
            // Elsewhere, what comes after a space can belong to it.
            let read_on = |mut end: usize, more: &Regex, is_done: fn(&str, &str) -> bool| {
                while let Some(more) = more.find(&text[end..])
                    && !is_done(&text[start..end], more.as_str())
                    // `build-mac.local:/etc` starts another.
                    && !text[end + more.end()..].starts_with(":/")
                {
                    end += more.end();
                }
                end
            };
            if is_personal(end) {
                // What looks like a file can be a folder: `Plan.v1 Files/a.csv`.
                end = read_on(end, &MORE, |path, more| {
                    path.ends_with(['/', '\\', '.', '!', '?'])
                        || ends_a_path(path) && !more.contains(['/', '\\'])
                });
                if !ends_a_path(&text[start..end]) {
                    let last = LAST.captures(&text[end..]);
                    end += last.map_or(0, |last| last["name"].len());
                }
            } else if start >= read_to {
                // It can also be what tells whose it is, as in
                // `/srv/Team.v1 Drive/ann/x`, so this goes as far as it can. What
                // was read for an earlier path holds no name, and is not read again.
                end = read_on(end, &REST, |path, _| path.ends_with(['/', '\\']));
            }
            if !is_personal(end) {
                read_to = read_to.max(end);
                continue;
            }
            at = closing.unwrap_or(end);
            let path = text[start..at].trim_end_matches(['.', ':', '!', '?']);
            paths.insert(path.replace(ENCODED_SPACE, " "));
        }
        paths
    }

    /// Whether a path from the root is in a home folder or on a disk someone
    /// added, or holds a name of theirs.
    fn is_personal(&self, path: &str, host: Option<&str>) -> bool {
        let folders = || {
            path[path.find('/').unwrap_or_default()..]
                .split('/')
                .filter(|part| !part.is_empty())
        };
        let is_home = self
            .home
            .as_ref()
            .is_some_and(|home| Path::new(path).starts_with(home));
        let first = folders().next().unwrap_or_default();
        is_home
            || (matches!(
                first,
                "home" | "Users" | "root" | "Volumes" | "mnt" | "media"
            ) && folders().nth(1).is_some())
            || host.is_some_and(|host| {
                // `build-mac` is also `build-mac.local`.
                let first = host.split('.').next().unwrap_or_default();
                let is = |name: &String| [host, first].iter().any(|h| name.eq_ignore_ascii_case(h));
                self.names.iter().any(is)
            })
            || self.holds_name(path)
    }

    /// Whether a path on a drive is on one someone added, or in a home folder, or
    /// holds a name of theirs. `C:` is the drive every Windows computer has.
    fn is_personal_drive(&self, path: &str) -> bool {
        // Windows takes either slash, and letters in either case, as the same.
        let folders = |path: &str| -> Vec<String> {
            let parts = path.split(['/', '\\']).filter(|part| !part.is_empty());
            parts.map(str::to_lowercase).collect()
        };
        let parts = folders(path);
        !path.starts_with(['C', 'c'])
            || parts.get(1).is_some_and(|first| first == "users")
            || self
                .home
                .as_ref()
                .is_some_and(|home| parts.starts_with(&folders(home)))
            || self.is_personal(&path[2..].replace('\\', "/"), None)
    }

    /// Whether a part of `path` is one of the names, whole: `ann` is in
    /// `/data/ann-old` and not in `/data/planning`.
    fn holds_name(&self, path: &str) -> bool {
        // A computer's name can hold spaces and signs, each with several spellings.
        let plain = |text: &str| {
            let text = SHELL_ESCAPE.replace_all(text, "$1");
            let text = text.replace(['\u{e000}', '\u{a0}', '\u{202f}'], " ");
            text.replace('\u{2019}', "'").to_lowercase()
        };
        let path = plain(path);
        self.names.iter().any(|name| {
            path.match_indices(&plain(name)).any(|(at, name)| {
                !path[..at].ends_with(char::is_alphanumeric)
                    && !path[at + name.len()..].starts_with(char::is_alphanumeric)
            })
        })
    }

    fn is_personal_address(&self, address: &str) -> bool {
        let address = percent_decoded(address);
        self.paths_in(&address)
            .iter()
            .any(|path| address.trim_start().starts_with(path))
    }

    /// `markdown` with each link to a local file written as its words, and each
    /// local picture as its description, or shown under the name `send` gives it.
    /// Also where the text holds those names.
    pub(crate) fn without_local_files(
        &self,
        markdown: &str,
        mut send: impl FnMut(LocalImage) -> Option<String>,
    ) -> (String, Vec<Range<usize>>) {
        struct Open<'a> {
            range: Range<usize>,
            /// The file it leads to, if that is here.
            local: Option<String>,
            is_image: bool,
            address: (LinkType, CowStr<'a>, CowStr<'a>),
            /// Where its words start in `words`, and end in the document.
            words: usize,
            end: Option<usize>,
        }
        let mut edits: Vec<(Range<usize>, Edit)> = Vec::new();
        let mut open: Vec<Open> = Vec::new();
        let mut words = String::new();
        // How many local pictures are open. The outermost stands for all in it.
        let mut pictures = 0_usize;
        let mut parser = Parser::new_ext(markdown, Options::ENABLE_FOOTNOTES).into_offset_iter();
        while let Some((event, range)) = parser.next() {
            let (is_image, link_type, dest, id) = match event {
                Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    id,
                    ..
                }) => (true, link_type, dest_url, id),
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    id,
                    ..
                }) => (false, link_type, dest_url, id),
                Event::End(TagEnd::Image | TagEnd::Link) => {
                    let Some(label) = open.pop() else { continue };
                    if let Some(around) = open.last_mut() {
                        around.end = Some(label.range.end);
                    }
                    if label.is_image && label.local.is_some() {
                        pictures -= 1;
                    }
                    let (link_type, dest, id) = &label.address;
                    let definitions = parser.reference_definitions();
                    let restored = label.is_image.then(|| {
                        // From the end of its words, so that no nest is read twice.
                        let words_end = label.end.unwrap_or(label.range.start + 2);
                        let rest = markdown.get(words_end..label.range.end);
                        let close = rest
                            .filter(|_| *link_type == LinkType::Inline)
                            .and_then(|rest| rest.find("]("));
                        let at = close.map(|close| words_end + close + 2);
                        image_dest(markdown, at, *link_type, dest, id, definitions)?.0
                    });
                    let restored = restored.flatten();
                    let local = restored.as_deref().and_then(local_image).or(label.local);
                    if local.is_some()
                        && let Some(definition) = definitions.get(id)
                    {
                        edits.push((definition.span.clone(), Edit::Words("")));
                    }
                    if let Some(path) = local.filter(|_| pictures == 0) {
                        let own_words = &words[label.words..];
                        let names_path = !self.paths_in(own_words).is_empty();
                        if label.is_image {
                            let is_path = names_path || own_words.contains(&path);
                            let alt = if is_path { "" } else { own_words.trim() };
                            let name = path.rsplit(['/', '\\']).next();
                            let image = LocalImage {
                                name: name.unwrap_or_default().to_owned(),
                                alt: alt.to_owned(),
                                path,
                            };
                            edits.push((label.range, Edit::Picture(image)));
                        } else if let Some(end) = label.end.filter(|_| !names_path) {
                            let close = markdown[end..label.range.end]
                                .find(']')
                                .map_or(end, |at| end + at);
                            let start = label.range.start;
                            edits.push((start..start + 1, Edit::Words("")));
                            edits.push((close..label.range.end, Edit::Words("")));
                        } else {
                            // Its words are the path, or it has none.
                            edits.push((label.range, Edit::Words("a local file")));
                        }
                    }
                    if open.is_empty() {
                        words.clear();
                    }
                    continue;
                }
                event => {
                    if let Some(label) = open.last_mut() {
                        label.end = Some(range.end);
                        match event {
                            Event::Text(part) | Event::Code(part) => words.push_str(&part),
                            Event::SoftBreak | Event::HardBreak => words.push(' '),
                            _ => {}
                        }
                    }
                    continue;
                }
            };
            let local = if is_image {
                local_image(&dest)
            } else {
                (link_type != LinkType::Email && self.is_personal_address(&dest))
                    .then(|| dest.to_string())
            };
            // The parser's range for `[label][]` ends before the empty label.
            let empty_label =
                matches!(link_type, LinkType::Collapsed) && markdown[range.end..].starts_with("[]");
            if is_image && local.is_some() {
                pictures += 1;
            }
            open.push(Open {
                range: range.start..range.end + if empty_label { 2 } else { 0 },
                local,
                is_image,
                address: (link_type, dest, id),
                words: words.len(),
                end: None,
            });
        }
        // The outermost change of a nest stands for all of it.
        edits.sort_by_key(|(at, _)| (at.start, std::cmp::Reverse(at.end)));
        let mut out = String::with_capacity(markdown.len());
        let mut names = Vec::new();
        let mut done = 0;
        for (at, edit) in edits {
            if at.start >= done {
                out.push_str(&markdown[done..at.start]);
                match edit {
                    Edit::Words(words) => out.push_str(words),
                    Edit::Picture(image) => {
                        let alt = as_words(&image.alt);
                        if let Some(name) = send(image) {
                            out.push_str(&format!("![{alt}]("));
                            names.push(out.len()..out.len() + name.len());
                            out.push_str(&name);
                            out.push(')');
                        } else if alt.is_empty() {
                            out.push_str(r"\[Image\]");
                        } else {
                            out.push_str(&format!(r"\[Image: {alt}\]"));
                        }
                    }
                }
            }
            done = done.max(at.end);
        }
        out.push_str(&markdown[done..]);
        (out, names)
    }
}

/// The file a picture's address names, or `None` for one on the web or one that
/// holds the picture itself.
fn local_image(address: &str) -> Option<String> {
    let address = address.trim();
    let is_web = address
        .strip_prefix("//")
        .and_then(|rest| rest.split('/').next())
        .is_some_and(|host| host.contains('.'));
    if is_web {
        return None;
    }
    let is_file = |address: &&str| {
        let scheme = address.get(..5);
        scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
    };
    // `C:_a.png` is what the parser leaves of `C:\_a.png`.
    let is_drive = |address: &&str| {
        let bytes = address.as_bytes();
        bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':')
    };
    let is_local = |address: &&str| is_file(address) || is_drive(address);
    normalize_local_image_ref(address).or_else(|| Some(address).filter(is_local).map(str::to_owned))
}

/// Whether `path` ends as a folder, the name of a file or a sentence does: `a/`,
/// `a.rs`, `a.`. It reads only the end, since a path can grow word by word.
fn ends_a_path(path: &str) -> bool {
    // As long as the extensions in [`MORE`], with their dot.
    let end = &path.as_bytes()[path.len().saturating_sub(11)..];
    let extension = end
        .iter()
        .rposition(|c| *c == b'.')
        .map(|dot| &end[dot + 1..]);
    path.ends_with(['/', '\\', '.', '!', '?'])
        || extension.is_some_and(|extension| {
            extension.first().is_some_and(u8::is_ascii_alphabetic)
                && extension.iter().all(u8::is_ascii_alphanumeric)
        })
}

/// `text` with its web address escapes read, and any other `%` as it is.
fn percent_decoded(text: &str) -> String {
    String::from_utf8_lossy(&urlencoding::decode_binary(text.as_bytes())).into_owned()
}

/// `words` written so that Markdown shows them as they are.
fn as_words(words: &str) -> String {
    let mut out = String::with_capacity(words.len());
    for c in words.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
