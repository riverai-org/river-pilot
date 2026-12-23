//! Prints briefs with this system's own web view and reads the PDFs back: their
//! text, links, images and page breaks.
//!
//! Uses `harness = false` so `main` runs on the real main thread, which every
//! web view needs, and speaks the `--list` protocol for `cargo nextest`. On
//! Linux a web view needs a display: with none, there is no test to list.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    net::TcpListener,
    path::Path,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use river_pilot_lib::{
    brief_pdf::{Paper, WebviewData, print_page},
    page_preview::{PagePreviews, protocol, scheme},
};

const NAME: &str = "a_brief_prints_whole_with_its_links_and_images";

/// The pages `tests/brief-pdf.test.ts` builds: from a Markdown brief with
/// everything in it, and from an HTML brief with styles of its own.
const EVERYTHING: &str = include_str!("fixtures/brief-pdf.html");
const STYLED: &str = include_str!("fixtures/brief-pdf-styled.html");

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let display = !cfg!(target_os = "linux")
        || ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some());
    // An option's value is not a name: nextest lists with `--format terse`.
    let chosen = args.iter().enumerate().all(|(index, arg)| {
        let value = index > 0 && ["--format", "--color"].contains(&args[index - 1].as_str());
        value || arg.starts_with('-') || NAME.contains(arg.as_str())
    });
    if !display || !chosen || args.iter().any(|arg| arg == "--ignored") {
        return;
    }
    if args.iter().any(|arg| arg == "--list") {
        println!("{NAME}: test");
        return;
    }
    let data = tempfile::tempdir().expect("making a directory for the web view");
    let app = tauri::Builder::default()
        .manage(PagePreviews::default())
        .manage(WebviewData(data.path().to_owned()))
        .register_asynchronous_uri_scheme_protocol(scheme(), protocol)
        .setup(|app| {
            let app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let result = check(&app).await;
                if let Err(error) = &result {
                    eprintln!("{NAME}: {error:#}");
                }
                app.exit(i32::from(result.is_err()));
            });
            Ok(())
        })
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("building the app");
    let code = app.run_return(|_, event| {
        // The printed page is the only window: its end is not the app's.
        if let tauri::RunEvent::ExitRequested {
            api, code: None, ..
        } = event
        {
            api.prevent_exit();
        }
    });
    drop(data);
    std::process::exit(code);
}

async fn check(app: &tauri::AppHandle) -> Result<()> {
    for paper in ["a4", "letter"] {
        everything_is_there(app, paper)
            .await
            .with_context(|| format!("The whole brief on {paper}"))?;
    }
    styled_links_work(app).await.context("An HTML brief")?;
    photos_keep_their_secrets(app).await.context("A photo")?;
    nothing_runs_or_loads(app).await.context("A hostile page")
}

async fn everything_is_there(app: &tauri::AppHandle, paper: &str) -> Result<()> {
    let pdf = print_page(app, EVERYTHING.to_owned(), Paper::named(paper)).await?;
    let pdf = Printed::read(&format!("everything-{paper}"), &pdf)?;
    let text = pdf.pages.join("\n");
    for part in [
        "Quarterly report",
        "December 17, 2026",
        "the code",
        "Section 14",
        "Column 12",
        "r39c12",
        "end79",
        "[Image not included: Lost chart]",
        "The end.",
    ] {
        ensure!(text.contains(&squeezed(part)), "{part:?} is missing");
    }
    // The fonts for these scripts come with macOS and Windows, not with every Linux.
    // macOS writes 日 as the radical that looks the same, and Korean in a character set
    // that viewers know and this reader does not, so neither is asked for.
    if !cfg!(target_os = "linux") {
        for part in ["Кириллица", "Ελληνικά", "本語"] {
            ensure!(text.contains(part), "{part:?} is missing");
        }
    }
    ensure!(
        (9..=16).contains(&pdf.pages.len()),
        "It took {} pages",
        pdf.pages.len()
    );
    for (number, page) in pdf.pages.iter().enumerate() {
        let picture = pdf.images.values().any(|pages| pages.contains(&number));
        ensure!(picture || !page.is_empty(), "Page {} is empty", number + 1);
        for heading in (1..=14)
            .map(|section| format!("Section{section}"))
            .chain(["Widetable", "Longcode", "Pictures"].map(str::to_owned))
        {
            ensure!(
                !page.ends_with(&heading) || picture,
                "{heading} is stranded at the end of page {}",
                number + 1
            );
        }
    }
    let far = pdf
        .pages
        .iter()
        .position(|page| page.contains("Section12The"))
        .context("Section 12 is missing")?;
    ensure!(
        pdf.addresses == BTreeSet::from(["https://example.com/report?a=b".to_owned()]),
        "It links to {:?}",
        pdf.addresses
    );
    ensure!(
        pdf.jumps == BTreeSet::from([(0, far)]),
        "Its links jump {:?}, not from page 0 to {far}",
        pdf.jumps
    );
    // The brief has four, all different, so one on two pages is one cut in half.
    // macOS makes a picture of each emoji too.
    ensure!(
        pdf.images.len() >= 4 && pdf.images.values().all(|pages| pages.len() == 1),
        "Pages with each image: {:?}",
        pdf.images
    );
    Ok(())
}

/// An HTML brief keeps its own look, and that costs it no link and no text.
async fn styled_links_work(app: &tauri::AppHandle) -> Result<()> {
    let pdf = print_page(app, STYLED.to_owned(), Paper::named("letter")).await?;
    let pdf = Printed::read("styled", &pdf)?;
    let expected: BTreeSet<String> = ["plain", "button", "faded", "blended", "shadow", "picture"]
        .map(|name| format!("https://example.com/{name}"))
        .into();
    ensure!(pdf.addresses == expected, "It links to {:?}", pdf.addresses);
    for part in ["Heading9", "Foldedaway"] {
        ensure!(pdf.pages[0].contains(part), "{part:?} is missing");
    }
    // Whatever the system's own colors: the engines print in light ones.
    ensure!(
        !pdf.pages[0].contains("Darkcolors"),
        "It printed in dark colors"
    );
    ensure!(pdf.size == (612, 792), "The paper is {:?}", pdf.size);
    Ok(())
}

/// A web view may copy a photo's file into the PDF whole, however the page names it.
async fn photos_keep_their_secrets(app: &tauri::AppHandle) -> Result<()> {
    let display = STANDARD.encode(include_bytes!("fixtures/brief-pdf-display.png"));
    let photo = STANDARD.encode(include_bytes!("fixtures/brief-pdf-photo.jpg"));
    for (index, shown) in [
        format!(r#"<img src="data:image/jpeg;base64,{photo}">"#),
        format!(r#"<p style="background: url('data:image/jpeg;base64,{photo}')">x</p>"#),
        format!(r#"<style>p {{ background: url("d\61 ta:image/jpeg;base64,{photo}") }}</style><p>x</p>"#),
        format!(
            r#"<img src="data:image/svg+xml;base64,{}">"#,
            STANDARD.encode(format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="32"><image width="48" height="32" href="d&#97;ta:image/jpeg;base64,{photo}"/></svg>"#
            ))
        ),
        format!(r#"<p style="background: url('data:image/png;base64,{display}')">x</p>"#),
    ]
    .into_iter()
    .enumerate()
    {
        let way = &shown[..40];
        let page = format!(
            "<!DOCTYPE html><html style='-webkit-print-color-adjust: exact'><body>{shown}</body></html>"
        );
        let pdf = print_page(app, page, Paper::named("a4")).await?;
        Printed::read(&format!("photo-{index}"), &pdf)?;
        let mut pdf = Document::load_mem(&pdf)?;
        pdf.decompress();
        let streams = || pdf.objects.values().filter_map(|object| object.as_stream().ok());
        let picture = |stream: &Stream| {
            let kind = stream.dict.get(b"Subtype").and_then(Object::as_name);
            kind.is_ok_and(|kind| kind == b"Image")
        };
        ensure!(streams().any(picture), "The picture is missing: {way}");
        let secret = b"Taken at home";
        ensure!(
            !streams().any(|stream| stream.content.windows(secret.len()).any(|part| part == secret)),
            "The PDF says where the photo was taken: {way}"
        );
        // The picture's own profile stays beside the system's: its colors need it.
        if cfg!(target_os = "macos") && shown.contains(&display) {
            let profiles = streams()
                .filter(|stream| stream.content.get(36..40) == Some(&b"acsp"[..]))
                .count();
            ensure!(profiles == 2, "The PDF has {profiles} color profiles");
        }
    }
    Ok(())
}

async fn nothing_runs_or_loads(app: &tauri::AppHandle) -> Result<()> {
    let mut reached = Vec::new();
    for (index, trick) in [
        r#"<link rel="stylesheet" href="http://HOST/">"#,
        r#"<style>@import url("http://HOST/");</style>"#,
        r#"<style>p { background: url("http://HOST/") }</style>"#,
        r#"<meta http-equiv="refresh" content="0; url=http://HOST/">"#,
        r#"<img src="http://HOST/">"#,
        r#"<iframe src="http://HOST/"></iframe>"#,
        r#"<img src="data:," onerror="document.body.textContent = 'ran'; fetch('http://HOST/')">"#,
        r#"<script>document.body.textContent = 'ran'; fetch('http://HOST/')</script>"#,
    ]
    .into_iter()
    .enumerate()
    {
        let outside = TcpListener::bind("127.0.0.1:0")?;
        outside.set_nonblocking(true)?;
        let trick_here = trick.replace("HOST", &outside.local_addr()?.to_string());
        let pdf = print_page(
            app,
            format!("<!DOCTYPE html><html><body><p>as written</p>{trick_here}</body></html>"),
            Paper::named("a4"),
        )
        .await
        .with_context(|| trick.to_owned())?;
        let text = Printed::read(&format!("hostile-{index}"), &pdf)?
            .pages
            .join("\n");
        ensure!(text.contains("aswritten"), "{trick} printed {text:?}");
        ensure!(!text.contains("ran"), "{trick} ran");
        if let Ok((mut stream, _)) = outside.accept() {
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
            let mut asked = [0; 200];
            let read = stream.read(&mut asked).unwrap_or(0);
            let asked = String::from_utf8_lossy(&asked[..read]).into_owned();
            reached.push(format!("{trick} asked {asked:?}"));
        }
    }
    ensure!(reached.is_empty(), "Reached the network: {reached:#?}");
    Ok(())
}

/// What a PDF holds, in the terms these tests ask about.
struct Printed {
    /// Each page's text, without its spaces: where they fall is the engine's business.
    pages: Vec<String>,
    addresses: BTreeSet<String>,
    /// The page each link within the document is on, and the page it leads to.
    jumps: BTreeSet<(usize, usize)>,
    /// The pages each image is drawn on: one cut in two would be on both.
    images: BTreeMap<ObjectId, BTreeSet<usize>>,
    size: (i64, i64),
}

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

impl Printed {
    /// Reads `pdf`, and keeps it as `name` in `RIVER_PILOT_BRIEF_PDFS` to look at.
    fn read(name: &str, pdf: &[u8]) -> Result<Self> {
        if let Some(kept) = std::env::var_os("RIVER_PILOT_BRIEF_PDFS") {
            std::fs::write(Path::new(&kept).join(name).with_extension("pdf"), pdf)?;
        }
        let document = Document::load_mem(pdf)?;
        // A system may sign what it prints with the user's name.
        if let Ok(about) = document.trailer.get(b"Info") {
            let about = document.dereference(about)?.1.as_dict()?;
            ensure!(!about.has(b"Author"), "The PDF names its author");
        }
        let ids: Vec<ObjectId> = document.page_iter().collect();
        let mut printed = Self {
            pages: Vec::new(),
            addresses: BTreeSet::new(),
            jumps: BTreeSet::new(),
            images: BTreeMap::new(),
            size: (0, 0),
        };
        for (index, id) in ids.iter().enumerate() {
            let number = u32::try_from(index + 1)?;
            printed
                .pages
                .push(squeezed(&document.extract_text(&[number])?));
            for link in document.get_page_annotations(*id)? {
                printed.follow(&document, &ids, index, link)?;
            }
            for image in document.get_page_images(*id)? {
                printed.images.entry(image.id).or_default().insert(index);
            }
        }
        let page = document.get_dictionary(ids[0])?;
        let size = document.dereference(page.get(b"MediaBox")?)?.1.as_array()?;
        printed.size = (
            size[2].as_float()?.round() as i64,
            size[3].as_float()?.round() as i64,
        );
        Ok(printed)
    }

    fn follow(
        &mut self,
        document: &Document,
        pages: &[ObjectId],
        from: usize,
        link: &Dictionary,
    ) -> Result<()> {
        let action = link
            .get(b"A")
            .ok()
            .and_then(|action| document.dereference(action).ok()?.1.as_dict().ok());
        if let Some(uri) = action.and_then(|action| action.get(b"URI").ok()) {
            let uri = document.dereference(uri)?.1.as_str()?;
            self.addresses
                .insert(String::from_utf8_lossy(uri).into_owned());
            return Ok(());
        }
        let Some(mut place) = link
            .get(b"Dest")
            .ok()
            .or_else(|| action.and_then(|action| action.get(b"D").ok()))
        else {
            return Ok(());
        };
        let named = document.catalog()?.get(b"Dests").ok();
        if let (Object::Name(name), Some(named)) = (place, named) {
            place = document.dereference(named)?.1.as_dict()?.get(name)?;
        }
        let place = document.dereference(place)?.1.as_array()?;
        let to = place[0].as_reference()?;
        if let Some(to) = pages.iter().position(|page| *page == to) {
            self.jumps.insert((from, to));
        }
        Ok(())
    }
}
