use crate::share_paths::{LocalImage, Names};

fn here() -> Names {
    Names {
        home: Some("/data/homes/ann".to_owned()),
        names: ["ann", "ann-laptop", "build-mac", "Bob's iMac (2)"]
            .map(str::to_owned)
            .to_vec(),
    }
}

/// `text` with none of its pictures sent, and those pictures.
fn as_text(text: &str) -> (String, Vec<LocalImage>) {
    let mut images = Vec::new();
    let describe = |image| {
        images.push(image);
        None
    };
    let (text, names) = here().without_local_files(text, describe);
    assert!(names.is_empty());
    (text, images)
}

fn paths_in(text: &str) -> Vec<String> {
    here().paths_in(text).into_iter().collect()
}

#[test]
fn a_path_that_says_whose_computer_it_is_on_is_listed() {
    for (text, path) in [
        ("See /home/bob/x.txt.", "/home/bob/x.txt"),
        ("`/Users/bob`", "/Users/bob"),
        ("(~/notes.md)", "~/notes.md"),
        (r"C:\Users\bob\x", r"C:\Users\bob\x"),
        ("/data/homes/ann/x", "/data/homes/ann/x"),
        // A disk someone added, or another computer.
        ("D:/work/x", "D:/work/x"),
        ("/Volumes/Disk/x", "/Volumes/Disk/x"),
        ("/mnt/data/x", "/mnt/data/x"),
        ("/media/bob/usb", "/media/bob/usb"),
        (r"\\server\share\x", r"\\server\share\x"),
        ("build-mac:/etc/fstab", "build-mac:/etc/fstab"),
        ("bob@build-mac:/var/x", "build-mac:/var/x"),
        ("file:///etc/hosts", "file:///etc/hosts"),
        // The user's or the computer's name, wherever it is.
        ("/srv/ann/x", "/srv/ann/x"),
        ("/tmp/ann-old/x", "/tmp/ann-old/x"),
        ("/etc/ann-laptop/x", "/etc/ann-laptop/x"),
        (r"C:\work\ann\x", r"C:\work\ann\x"),
        // However it is written.
        ("href=\"&#47;home/bob/x\"", "/home/bob/x"),
        ("%2Fhome%2Fbob%2Fx at 100%", "/home/bob/x"),
        ("cc -I/home/bob/inc", "/home/bob/inc"),
        ("http://localhost:3000/?file=/home/bob/x", "/home/bob/x"),
        ("PATH=/usr/bin:/home/bob/bin", "/home/bob/bin"),
        ("{\"cwd\":\"/home/bob\"}", "/home/bob"),
        ("<img src=/home/bob/a.png>", "/home/bob/a.png"),
        ("at /home/bob/a.rs:12:3", "/home/bob/a.rs"),
        ("//home/bob/x", "//home/bob/x"),
        ("see ~bob/notes.md", "~bob/notes.md"),
        ("scp a@build-mac.local:/etc/x", "build-mac.local:/etc/x"),
        ("/tmp/build-mac-backup/x", "/tmp/build-mac-backup/x"),
        ("-I/home/bob/inc", "/home/bob/inc"),
        ("`-isystem/home/bob/inc`", "/home/bob/inc"),
        ("file:///D:/work/x", "file:///D:/work/x"),
        (r"\\\\server\\share\\x", r"\\\\server\\share\\x"),
        (r"\\?\C:\Users\bob", r"\\?\C:\Users\bob"),
        (r"c:\users\bob\x", r"c:\users\bob\x"),
        ("[x](vscode://file/home/bob/x.rs:12)", "/home/bob/x.rs"),
        (
            "vscode://file/Users/bob/My%20Files/x",
            "/Users/bob/My Files/x",
        ),
        ("cursor://file/C:/Users/bob/x", "C:/Users/bob/x"),
        ("c:/users/bob/x", "c:/users/bob/x"),
        ("d:/work/client.txt", "d:/work/client.txt"),
        ("d:/secret.txt", "d:/secret.txt"),
        ("in d:/work and", "d:/work"),
        ("(d:/dev/client/)", "d:/dev/client/"),
        (r"d:\x", r"d:\x"),
        (r"d:\new\x", r"d:\new\x"),
        (r"c:\users\bob", r"c:\users\bob"),
        ("c:/home/bob/y", "c:/home/bob/y"),
        (r"c:\home\bob\y", r"c:\home\bob\y"),
        (r"C:\\mnt\\data\\y", r"C:\\mnt\\data\\y"),
        ("vscode://file/d:/secret.txt", "d:/secret.txt"),
        ("in `d:/work/x y.txt` now", "d:/work/x y.txt"),
        ("d:/work/g h/x", "d:/work/g h/x"),
        ("x:/home/bob/y", "x:/home/bob/y"),
        (r"d:\x\notes.txt", r"d:\x\notes.txt"),
        // Right after a web address.
        ("1,https://example.com,/Users/bob/x.csv", "/Users/bob/x.csv"),
        (r"1,https://example.com/a,C:\Users\bob\x", r"C:\Users\bob\x"),
        ("https://example.com,~/x", "~/x"),
        ("http://localhost:3000?file=/home/bob/x", "/home/bob/x"),
        ("url=https://example.com;dir=/home/bob/x", "/home/bob/x"),
        ("(https://example.com)/home/bob/x", "/home/bob/x"),
        // With spaces in it.
        (
            "in /Users/bob/My Files/a.txt now",
            "/Users/bob/My Files/a.txt",
        ),
        ("~/a%20b%20c/d.txt", "~/a b c/d.txt"),
        (
            "in /Users/bob/Tax Return 2026.pdf.",
            "/Users/bob/Tax Return 2026.pdf",
        ),
        (
            "in /Users/bob/My Big Files/a b.txt, now",
            "/Users/bob/My Big Files/a b.txt",
        ),
        ("in /home/bob/x since version 1.2 of it", "/home/bob/x"),
        ("see /home/bob/a.rs and b.rs", "/home/bob/a.rs"),
        ("cp /home/bob/ src/main.rs", "/home/bob/"),
        (
            "in /Users/bob/Tax Return 2026.parquet",
            "/Users/bob/Tax Return 2026.parquet",
        ),
        ("\"/srv/Shared Drive/ann/x\"", "/srv/Shared Drive/ann/x"),
        (
            "in /srv/Shared Drive/ann/report.csv now",
            "/srv/Shared Drive/ann/report.csv",
        ),
        (
            "`/srv/My Shared Drive/ann/x.csv`",
            "/srv/My Shared Drive/ann/x.csv",
        ),
        (
            r"C:\Program Files\ann\my notes.txt",
            r"C:\Program Files\ann\my notes.txt",
        ),
        (
            "in /srv/Shared.v1 Drive/ann/report.csv now",
            "/srv/Shared.v1 Drive/ann/report.csv",
        ),
        ("`/srv/a.b c.d e/ann/x.csv`", "/srv/a.b c.d e/ann/x.csv"),
        ("/srv/Team & Co/ann/x.csv", "/srv/Team & Co/ann/x.csv"),
        ("/srv/Bob's R + D/ann/x", "/srv/Bob's R + D/ann/x"),
        ("/srv/Drive #2 @work/ann/x", "/srv/Drive #2 @work/ann/x"),
        ("/srv/Drive (old)/ann/x", "/srv/Drive (old)/ann/x"),
        (
            "/srv/Drive (old) files/ann/x",
            "/srv/Drive (old) files/ann/x",
        ),
        ("/srv/Smith, Bob/ann/x.csv", "/srv/Smith, Bob/ann/x.csv"),
        ("/srv/Two  spaces/ann/x", "/srv/Two  spaces/ann/x"),
        ("/srv/Hard\u{a0}space/ann/x", "/srv/Hard\u{a0}space/ann/x"),
        ("/srv/Bob's iMac (2)/x", "/srv/Bob's iMac (2)/x"),
        (
            "/srv/Bob\u{2019}s%20iMac%20(2)/x",
            "/srv/Bob\u{2019}s iMac (2)/x",
        ),
        ("/srv/Smith,Bob/ann/x", "/srv/Smith,Bob/ann/x"),
        ("/srv/Drive(old)2/ann/x", "/srv/Drive(old)2/ann/x"),
        ("/Users/bob/Copy(2)/x", "/Users/bob/Copy(2)/x"),
        // Written for a shell.
        (
            r"ls /srv/Bob\'s\ iMac\ \(2\)/x",
            r"/srv/Bob\'s\ iMac\ \(2\)/x",
        ),
        (
            r"cp /srv/Shared\ Drive/ann/report.csv .",
            r"/srv/Shared\ Drive/ann/report.csv",
        ),
        (
            r"`cd /srv/My\ Shared\ Drive/ann`",
            r"/srv/My\ Shared\ Drive/ann",
        ),
        (r"cat ~/My\ Files/x\ y.txt", r"~/My\ Files/x\ y.txt"),
        (r"rm /home/bob/My\ Files/x", r"/home/bob/My\ Files/x"),
        (
            r"cd /srv/Bob\'s\ Drive\ \(old\)/ann/x",
            r"/srv/Bob\'s\ Drive\ \(old\)/ann/x",
        ),
        (r#"{"p":"\/home\/bob\/x"}"#, "/home/bob/x"),
        (r#"{"p":"\/srv\/My Drive\/ann"}"#, "/srv/My Drive/ann"),
        // Shown whole, since what is confirmed is what is shown.
        ("in /Users/bob/Client Alpha now", "/Users/bob/Client Alpha"),
        ("in ~/iCloud Drive/Tax 2026, and", "~/iCloud Drive/Tax 2026"),
        ("/Users/bob/Copy (2)", "/Users/bob/Copy (2)"),
        (
            "to /Users/bob/Reports (2026)/first.csv now",
            "/Users/bob/Reports (2026)/first.csv",
        ),
        (
            "/Users/bob/Bob's Files/R & D/x",
            "/Users/bob/Bob's Files/R & D/x",
        ),
        ("see /home/bob/x (in docs/a.md)", "/home/bob/x"),
        ("In /Users/bob/repo. Next we", "/Users/bob/repo"),
        ("in _/home/bob/x/_ and", "/home/bob/x/_"),
        (
            "/Users/bob/Plan.v1 Files/a.csv",
            "/Users/bob/Plan.v1 Files/a.csv",
        ),
        // Two paths that could be one.
        ("cp /home/bob/a.rs src/b.rs", "/home/bob/a.rs src/b.rs"),
        ("cmp /etc/hosts docs/ann/hosts", "/etc/hosts docs/ann/hosts"),
        (
            "\"/Users/bob/Year 1 (new), v2.txt\" x",
            "/Users/bob/Year 1 (new), v2.txt",
        ),
        (r"`C:\Users\bob\To Do.txt` `x`", r"C:\Users\bob\To Do.txt"),
        ("it's '/home/bob/x\nand' y", "/home/bob/x"),
    ] {
        assert_eq!(paths_in(text), [path], "{text}");
    }
}

/// Also one in the text after a path that is not listed.
#[test]
fn each_of_several_paths_is_listed() {
    for text in [
        "/etc/a w/x=/home/bob/inc, /Users/bob/lib",
        "/home/bob/inc A=/Users/bob/lib",
        r"PATH=C:\Windows\;/home/bob/inc:C:\Windows\ /Users/bob/lib",
        "/usr/bin/cc -I/home/bob/inc; -L/Users/bob/lib",
        "`/home/bob/inc` /Users/bob/lib /etc/hosts w/x /home/bob/inc",
    ] {
        assert_eq!(
            paths_in(text),
            ["/Users/bob/lib", "/home/bob/inc"],
            "{text}"
        );
    }
    let text = "/etc/a w/x=/srv/My Drive/x=/srv/Shared Drive/ann/x";
    assert_eq!(paths_in(text), [text]);
}

/// Windows can keep a home folder anywhere, and its name may be no help.
#[test]
fn a_home_folder_on_windows_is_listed_wherever_it_is() {
    let here = Names {
        home: Some(r"C:\Profile\dev".to_owned()),
        names: Vec::new(),
    };
    for path in [r"C:\Profile\dev\x", "c:/profile/dev/x", r"C:\\Profile\\dev"] {
        assert_eq!(here.paths_in(path), [path.to_owned()].into());
    }
    assert!(
        here.paths_in(r"C:\Profile\device\x C:\Windows\x")
            .is_empty()
    );
}

#[test]
fn a_path_every_computer_has_is_not() {
    for text in [
        "/etc/fstab /usr/local/bin/x /opt/tool /var/log/syslog /tmp/x /proc/1/maps",
        "/System/Library/x /Applications/X.app /home /Users/",
        r"C:\Windows\System32 C:/Program Files/x",
        "https://example.com/home/bob https://github.com/ann/repo //cdn.example.com/ann/x.png",
        "ssh://git@github.com/ann/x.git git@github.com:ann/x.git",
        "use `file://` or file:// links, ~/ or D:/ or ~3/4",
        "https://app.example.com/#/home/dashboard https://example.com/a/b#/home/x",
        "cp /etc/fstab ./ann/x; `/usr/bin/git diff src/x.rs` cmp /etc/ docs/ann/hosts",
        "http://[::1]:3000/home/bob http://[::1]/home/bob",
        "vscode://file/1:/x c:/windows/system32 c:/dev/x",
        r"'\\x20\n' \\n\t \\w\d \\b\c a:\n",
        "src/home/bob.rs ./home/bob ../Users/bob app/Users/list.tsx",
        r"and/or 1/2 ~5 a~/b s/home/x/ /docs/home/bob /planning/annual \\d+\\w \\n\\t",
    ] {
        assert!(paths_in(text).is_empty(), "{text}: {:?}", paths_in(text));
    }
}

#[test]
fn local_pictures_and_links_become_words() {
    for (source, published) in [
        (
            "A ![The *first*](/home/bob/01.png 'T') ![](shots/2.png) z",
            r"A \[Image: The first\] \[Image\] z",
        ),
        (
            "![~/a.png](~/a.png) ![x](file:///tmp/a.png)",
            r"\[Image\] \[Image: x\]",
        ),
        (
            "![One][a] ![b][]\n\n[a]: /home/bob/a\n[b]: </x y>",
            "\\[Image: One\\] \\[Image: b\\]\n\n\n",
        ),
        ("[the `code`](/home/bob/a.rs#L3)", "the `code`"),
        ("[a \\] `]` **b**](/home/bob/a.rs)", "a \\] `]` **b**"),
        (
            "[~/a](~/a) <file:///home/bob/a> [](~/a)",
            "a local file a local file a local file",
        ),
        (
            "[![Shot](a.png)](https://example.com)",
            r"[\[Image: Shot\]](https://example.com)",
        ),
        ("[![Shot](a.png)](~/a.png)", r"\[Image: Shot\]"),
        (
            "![cdn](< //cdn.example.com/a.png>)",
            "![cdn](< //cdn.example.com/a.png>)",
        ),
        ("![a ![b](b.png) c](a.png)", r"\[Image: a b c\]"),
        ("![[x](https://e.com)](a.png)", r"\[Image: x\]"),
        (
            "Note[^1]\n\n[^1]: a\n\n    ![x](a.png)\n",
            "Note[^1]\n\n[^1]: a\n\n    \\[Image: x\\]\n",
        ),
    ] {
        assert_eq!(as_text(source).0, published, "{source}");
    }
    let (_, images) = as_text("![Two  words](C:/shots/3.png)");
    assert_eq!((&*images[0].name, &*images[0].alt), ("3.png", "Two  words"));
}

#[test]
fn a_picture_that_is_sent_stays_where_it_is() {
    let source = "[![A *b* (1)](one.png)](https://e.com) ![C](~/two.png) ![D](one.png)\n\n![E][e]\n\n[e]: <o ne.png> 'T'\n";
    let (text, names) = here().without_local_files(source, |image| {
        (!image.path.contains("two")).then(|| format!("<{}>", image.path))
    });
    assert_eq!(
        text,
        r"[![A b \(1\)](<one.png>)](https://e.com) \[Image: C\] ![D](<one.png>)".to_owned()
            + "\n\n![E](<o ne.png>)\n\n\n"
    );
    let names: Vec<&str> = names.into_iter().map(|at| &text[at]).collect();
    assert_eq!(names, ["<one.png>", "<one.png>", "<o ne.png>"]);
}

#[test]
fn everything_else_is_published_as_written() {
    let source = "# Title\r\n\r\n![web](https://example.com/a.png) ![cdn](//cdn.example.com/a.png)\r\n\
        ![data](data:image/png;base64,AA==) [site](/docs/intro.md) [near](other.md) [top](#title)\r\n\
        </home/a@example.com> [r]\r\n\r\n[r]: https://example.com/r 'T'\r\n[unused]: docs/a.md\r\n\r\n\
        ```md\r\n![code](/home/bob/a.png)\r\n```\r\n`![code](a.png)` <img src=\"/home/bob/a.png\">\r\n";
    let (text, images) = as_text(source);
    assert_eq!(text, source);
    assert!(images.is_empty());
}

/// A small seeded generator, so a failure names the round that made it.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % sides as u64).unwrap()
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.roll(of.len())]
    }

    /// A path that says something about its user and holds `mark`.
    fn personal(&mut self, mark: &str) -> String {
        let folder = self.pick(&[
            "/home/bob/",
            "/Users/bob/",
            "~/",
            "/root/",
            "/Volumes/Disk/",
            "/mnt/",
            "/media/usb/",
            "/srv/ann/",
            "/srv/Shared Drive/ann/",
            "/srv/Shared.v1 Drive/ann/",
            "/srv/R & D/ann/",
            r"/srv/Shared\ Drive/ann/",
            "/srv/Smith, Bob/ann/",
            r"/srv/Bob\'s\ iMac\ \(2\)/",
            "/srv/Bob's iMac (2)/",
            "/data/homes/ann/",
            "C:/Users/bob/",
            r"C:\Users\bob\",
            "D:/",
            "d:/",
            "d:/work/",
            "c:/users/bob/",
            r"c:\users\bob\",
            r"e:\",
            r"E:\x\",
            r"\\server\share\",
            "file:///",
            "FILE:/",
            "file:C:/",
            "build-mac:/etc/",
            "build-mac.local:/etc/",
            "///home/bob/",
        ]);
        let path = format!(
            "{folder}{}{mark}",
            self.pick(&[
                "",
                "a/",
                ".b/",
                "d_e-f/",
                "\u{e9}/",
                "100%/",
                "g h/",
                "i%20j%20k/"
            ])
        );
        let path = path + self.pick(&["", ".png", ".rs:12", "/", "?x=1", "#L3"]);
        let escapes = self.roll(4);
        let escaped = |c: char| match (escapes, c) {
            (0, '/' | '.' | '_') => format!("%{:02X}", u32::from(c)),
            (1, '/' | ':' | '\\') => format!("&#{};", u32::from(c)),
            _ => c.to_string(),
        };
        path.chars().map(escaped).collect()
    }

    /// `path` in one of the places a document names one.
    fn placed(&mut self, path: &str) -> String {
        match self.roll(19) {
            0 => format!("words {path} words"),
            1 => format!("`{path}`"),
            2 => format!("({path})."),
            3 => format!("![x]({path})"),
            4 => format!("[words](<{path}> 'T')"),
            5 => format!("[r{path}]: {path}"),
            6 => format!("<img alt=x src={path}>"),
            7 => format!("<a href=\"{path}\">x</a>"),
            8 => format!("<p style='background:url({path})'>x</p>"),
            9 => format!("{{\"at\":\"{path}\",\"n\":1}}"),
            10 => format!("KEY={path};"),
            11 => format!(r"PATH=C:\Windows\;{path}"),
            12 => format!(r"C:\Windows\ {path}"),
            13 => format!("In {path}. Next word"),
            14 => format!("/usr/bin:{path}"),
            15 => format!("_{path}_"),
            16 => format!("**{path}** __{path}__"),
            17 => format!("~~{path}~~"),
            _ => format!("- {path}\n"),
        }
    }
}

/// No path that says something about its user is sent without being listed, and
/// no other path is listed.
#[test]
fn every_personal_path_that_is_left_is_listed() {
    let names = here();
    for round in 1..=20_000_u64 {
        let mut dice = Dice(round.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let marks: Vec<String> = (0..1 + dice.roll(5)).map(|n| format!("MARK{n}")).collect();
        let mut document = String::new();
        for mark in &marks {
            let path = dice.personal(mark);
            document += &dice.placed(&path);
            document += dice.pick(&[
                "\n\n",
                "\n",
                " ",
                " /etc/fstab ",
                " https://example.com/home/bob ",
            ]);
        }
        let (markdown, _) = as_text(&document);
        for sent in [document, markdown] {
            let listed = names.paths_in(&sent);
            for mark in &marks {
                let is_listed = listed.iter().any(|path| path.contains(mark.as_str()));
                assert!(
                    is_listed || !sent.contains(mark.as_str()),
                    "round {round}: {mark} of {listed:?} in\n{sent}"
                );
            }
            assert!(
                listed.iter().all(|path| path.contains("MARK")),
                "round {round}: {listed:?}"
            );
        }
    }
}

/// Each part of a document is read once, however it is nested or repeated.
#[test]
fn no_document_takes_long_to_read() {
    let many = |part: &str| part.repeat(40_000);
    for source in [
        many("![") + &many("](a.png)"),
        many("![x /home/bob/a ") + &many("](a.png)"),
        many("![x /home/bob/a ") + &many("](https://example.com)"),
        many("![x /home/bob/a ") + &many(r"](C:\_a.png)"),
        many("![x") + &many("][a]") + "\n\n[a]: C:\\_a.png",
        many("[") + &many("](~/a)"),
        many("/home/"),
        many("/home/bob:"),
        many("a:/"),
        many(r"\\"),
        many("%2F&#47;"),
        many("vscode://file/a:") + "home/bob/x",
        "/home/bob/a".to_owned() + &many(" w/"),
        "/srv/a".to_owned() + &many(" w/x"),
        "/etc/a".to_owned() + &many(" -I/a"),
        "/etc/a.b".to_owned() + &many(" c.d=/a.b"),
        "/etc/a".to_owned() + &many(" & 's + /a"),
        "/etc/a".to_owned() + &many(r"\ "),
        "/etc/a".to_owned() + &many(r"\(\/a"),
        "/home/bob/a".to_owned() + &many(" (b) A"),
        "/etc/a".to_owned() + &many(", b (/a)"),
        "/etc/a".to_owned() + &many(" w/x=/a"),
        r"C:\Windows\a".to_owned() + &many(" -I/a"),
        many("/a b/c "),
        many("'/home/bob \"/home/bob "),
        many("[^1]: ") + &many("> "),
    ] {
        let start = std::time::Instant::now();
        let (text, _) = as_text(&source);
        here().paths_in(&text);
        // Milliseconds alone; a busy machine can take many times that.
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }
}

/// Markdown takes a backslash before a sign for an escape. In a Windows path it
/// is a separator, as the window reads it when it draws the picture.
#[test]
fn a_picture_on_windows_keeps_its_whole_path() {
    for (text, path) in [
        (
            r"![Chart](C:\repo\_out\chart.png)",
            r"C:\repo\_out\chart.png",
        ),
        (r"![Chart](.\_shots\-a.png)", r".\_shots\-a.png"),
        (r"![Chart](<C:\my files\_a.png>)", r"C:\my files\_a.png"),
        (
            "![Chart][one]\n\n[one]: C:\\repo\\_out\\chart.png",
            r"C:\repo\_out\chart.png",
        ),
        (
            "![one]\n\n[one]: C:\\repo\\_out\\chart.png",
            r"C:\repo\_out\chart.png",
        ),
        // A picture in the words of another.
        (r"![a ![b](.\_b.png)](C:\_a.png)", r"C:\_a.png"),
        // Elsewhere it is an escape.
        (r"![Chart](shots/\_a.png)", "shots/_a.png"),
    ] {
        let (_, images) = as_text(text);
        let paths: Vec<_> = images.iter().map(|image| &*image.path).collect();
        assert_eq!(paths, [path], "{text}");
    }
}
