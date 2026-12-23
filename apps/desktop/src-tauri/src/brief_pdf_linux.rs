//! Printing a brief on Linux, where WebKitGTK leaves every link out of the PDF.
//!
//! Before it prints, each link and each place a link leads to gets a
//! background only the PDF can tell apart: a color that is its number, at the
//! least opacity there is, which no eye sees. WebKitGTK writes each one as a
//! filled shape. Afterwards those shapes say where the links are, and a real
//! link goes over each.

use std::{cell::RefCell, collections::HashMap, path::Path, rc::Rc};

use anyhow::{Context, Result};
use gtk::{gio, glib};
use lopdf::{Dictionary, Document, Object, ObjectId, content::Content, dictionary};
use serde::Deserialize;
use tauri::WebviewWindow;
use webkit2gtk::{PrintOperation, PrintOperationExt, SettingsExt, WebViewExt};

use super::{Done, Paper, on_web_view};

/// Marks the page's links and says, in the order of their numbers from 1,
/// where each leads: `uri` for an address, `to` for the number of a place in
/// the page, neither for such a place. A mark is a background where the
/// element has none of its own, else an outline, which takes no room either.
const MARK_LINKS: &str = r#"(() => {
  const marks = [];
  const mark = (element, entry) => {
    const number = marks.push(entry);
    const color = `rgb(${number >> 16} ${(number >> 8) & 255} ${number & 255} / 0.4%)`;
    const { backgroundColor, backgroundImage } = getComputedStyle(element);
    const plain = backgroundColor === 'rgba(0, 0, 0, 0)' && backgroundImage === 'none';
    if (plain) element.style.setProperty('background-color', color, 'important');
    else element.style.setProperty('outline', `1px solid ${color}`, 'important');
    return number;
  };
  const places = new Map();
  for (const link of document.querySelectorAll('a[href]')) {
    const href = link.getAttribute('href');
    let entry = { uri: href };
    if (href.startsWith('#')) {
      const place = document.getElementById(decodeURIComponent(href.slice(1)));
      if (!place) continue;
      if (!places.has(place)) places.set(place, mark(place, {}));
      entry = { to: places.get(place) };
    }
    mark(link, entry);
    // A link's own background covers its line of text, not an image in it.
    for (const image of link.querySelectorAll('img, svg')) mark(image, entry);
  }
  return JSON.stringify(marks);
})()"#;

/// The opacity of a mark, and how far from it a PDF's four decimals may be.
const MARK_OPACITY: f64 = 1.0 / 255.0;
const OPACITY_ERROR: f64 = 0.0005;

#[derive(Clone, Debug, Default, Deserialize)]
struct Mark {
    uri: Option<String>,
    to: Option<usize>,
}

pub async fn print(window: &WebviewWindow, paper: Paper, path: &Path) -> Result<()> {
    let file = glib::filename_to_uri(path, None).context("Naming the PDF")?;
    let marks = std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
    let marked = marks.clone();
    on_web_view(window, move |webview, done| {
        let view = webview.inner();
        // The page loaded with JavaScript off and its policy allows none. This turns it
        // on for the script below alone, in a world of its own.
        if let Some(settings) = view.settings() {
            settings.set_enable_javascript_markup(false);
            settings.set_enable_javascript(true);
        }
        let page = view.clone();
        view.evaluate_javascript(
            MARK_LINKS,
            Some("river-pilot-brief-pdf"),
            None,
            None::<&gio::Cancellable>,
            move |result| match result {
                Ok(value) => {
                    *marked.lock() = value.to_string();
                    start(&page, paper, &file, done);
                }
                Err(error) => done.tell(Err(error).context("Finding the page's links")),
            },
        );
    })
    .await?;
    let marks: Vec<Mark> =
        serde_json::from_str(&marks.lock()).context("Reading the page's links")?;
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut pdf = Document::load(&path).context("Reading the printed PDF")?;
        add_links(&mut pdf, &marks)?;
        merge_copies(&mut pdf);
        pdf.save(&path).context("Writing the PDF's links")?;
        Ok(())
    })
    .await?
}

fn start(view: &webkit2gtk::WebView, paper: Paper, file: &str, done: Done) {
    let settings = gtk::PrintSettings::new();
    // GTK's own file printer, which it names in the user's language. WebKitGTK
    // fails rather than print on another when it finds none of that name.
    settings.set_printer(&glib::dgettext(Some("gtk30"), "Print to File"));
    settings.set("output-file-format", Some("pdf"));
    settings.set("output-uri", Some(file));
    let setup = gtk::PageSetup::new();
    setup.set_paper_size(&gtk::PaperSize::new_custom(
        "brief",
        "brief",
        paper.width,
        paper.height,
        gtk::Unit::Points,
    ));
    setup.set_top_margin(paper.margin, gtk::Unit::Points);
    setup.set_bottom_margin(paper.margin, gtk::Unit::Points);
    setup.set_left_margin(paper.margin, gtk::Unit::Points);
    setup.set_right_margin(paper.margin, gtk::Unit::Points);
    let operation = PrintOperation::new(view);
    operation.set_print_settings(&settings);
    operation.set_page_setup(&setup);
    let done = Rc::new(done);
    let failed = done.clone();
    operation.connect_failed(move |_, error| {
        failed.tell(Err(error.clone()).context("WebKitGTK could not print the page"));
    });
    // WebKitGTK says `finished` after `failed` too; `Done` keeps the first word.
    let held = RefCell::new(Some(operation.clone()));
    operation.connect_finished(move |_| {
        done.tell(Ok(()));
        held.take();
    });
    operation.print();
}

/// `[a b c d e f]`, as PDF writes a transform.
type Matrix = [f64; 6];

/// `inner` applied first, then `outer`.
fn then([a, b, c, d, e, f]: Matrix, [g, h, i, j, k, l]: Matrix) -> Matrix {
    [
        a * g + b * i,
        a * h + b * j,
        c * g + d * i,
        c * h + d * j,
        e * g + f * i + k,
        e * h + f * j + l,
    ]
}

/// A shape a mark drew: its number, the page it is on, and its box there,
/// `[left, bottom, right, top]`.
struct Found {
    number: usize,
    page: ObjectId,
    area: [f64; 4],
}

/// Puts a link over each shape `marks` drew in `pdf`.
fn add_links(pdf: &mut Document, marks: &[Mark]) -> Result<()> {
    let pages: Vec<ObjectId> = pdf.page_iter().collect();
    let mut found = Vec::new();
    for page in &pages {
        find_marks(pdf, *page, &mut found)?;
    }
    let mut links: HashMap<ObjectId, Vec<Object>> = HashMap::new();
    for Found { number, page, area } in &found {
        let (name, target): (_, Object) =
            match number.checked_sub(1).and_then(|index| marks.get(index)) {
                Some(Mark { uri: Some(uri), .. }) => (
                    "A",
                    dictionary! { "S" => "URI", "URI" => Object::string_literal(uri.as_str()) }
                        .into(),
                ),
                Some(Mark { to: Some(to), .. }) => {
                    let Some(place) = found.iter().find(|place| place.number == *to) else {
                        continue;
                    };
                    let [left, _, _, top] = place.area;
                    let view = vec![
                        place.page.into(),
                        "XYZ".into(),
                        left.into(),
                        top.into(),
                        Object::Null,
                    ];
                    ("Dest", view.into())
                }
                _ => continue,
            };
        let link = pdf.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => area.map(Object::from).to_vec(),
            "Border" => vec![0.into(), 0.into(), 0.into()],
            "F" => 4,
            name => target,
        });
        links.entry(*page).or_default().push(link.into());
    }
    for (page, links) in links {
        // WebKitGTK writes none of its own; if it ever does, these replace them.
        pdf.get_dictionary_mut(page)?.set("Annots", links);
    }
    Ok(())
}

/// Collects the shapes marks drew on `page`.
fn find_marks(pdf: &Document, page: ObjectId, found: &mut Vec<Found>) -> Result<()> {
    let page_dict = pdf.get_dictionary(page)?;
    let Ok(styles) = pdf
        .get_dict_in_dict(page_dict, b"Resources")
        .and_then(|resources| pdf.get_dict_in_dict(resources, b"ExtGState"))
    else {
        return Ok(()); // An empty page has no styles, and no marks.
    };
    let is_mark = |name: &Object| -> Option<bool> {
        let style = pdf.get_dict_in_dict(styles, name.as_name().ok()?).ok()?;
        let opacity = style.get(b"ca").ok()?.as_float_f64().ok()?;
        Some((opacity - MARK_OPACITY).abs() < OPACITY_ERROR)
    };
    // The transform, the fill color as a number, and whether a mark is drawing.
    let mut state: (Matrix, usize, bool) = ([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0, false);
    let mut saved = Vec::new();
    let mut shape: Vec<(f64, f64)> = Vec::new();
    for operation in Content::decode(&pdf.get_page_content(page))?.operations {
        let numbers: Vec<f64> = operation
            .operands
            .iter()
            .filter_map(|operand| operand.as_float_f64().ok())
            .collect();
        match (operation.operator.as_str(), numbers.as_slice()) {
            ("q", _) => saved.push(state),
            ("Q", _) => state = saved.pop().unwrap_or(state),
            ("cm", &[a, b, c, d, e, f]) => state.0 = then([a, b, c, d, e, f], state.0),
            ("rg", parts) => {
                state.1 = parts.iter().fold(0, |color, part| {
                    (color << 8) | (part * 255.0).round() as usize
                });
            }
            // A style that says nothing of opacity leaves it as it was.
            ("gs", _) => {
                let mark = operation.operands.first().and_then(is_mark);
                state.2 = mark.unwrap_or(state.2);
            }
            ("re", &[x, y, width, height]) => {
                let (right, top) = (x + width, y + height);
                shape.extend([(x, y), (right, y), (x, top), (right, top)]);
            }
            ("m" | "l" | "c" | "v" | "y", points) => {
                shape.extend(points.chunks_exact(2).map(|point| (point[0], point[1])));
            }
            // A path that only clips draws nothing.
            ("n", _) => shape.clear(),
            ("f" | "f*" | "S" | "s" | "B" | "B*" | "b" | "b*", _) => {
                let shape = std::mem::take(&mut shape);
                let ([a, b, c, d, e, f], number, true) = state else {
                    continue;
                };
                let area = shape
                    .iter()
                    .map(|(x, y)| (a * x + c * y + e, b * x + d * y + f))
                    .map(|(x, y)| [x, y, x, y])
                    .reduce(|[left, bottom, right, top], [x, y, ..]| {
                        [left.min(x), bottom.min(y), right.max(x), top.max(y)]
                    });
                found.extend(area.map(|area| Found { number, page, area }));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Keeps one of the streams that are the same: WebKitGTK writes a whole font
/// again for each place that uses it.
fn merge_copies(pdf: &mut Document) {
    let mut kept: HashMap<&[u8], (ObjectId, &Dictionary)> = HashMap::new();
    let mut copies: HashMap<ObjectId, ObjectId> = HashMap::new();
    for (id, object) in &pdf.objects {
        let Object::Stream(stream) = object else {
            continue;
        };
        let (first, dict) = *kept.entry(&stream.content).or_insert((*id, &stream.dict));
        if first != *id && *dict == stream.dict {
            copies.insert(*id, first);
        }
    }
    pdf.traverse_objects(|object| {
        if let Object::Reference(id) = object
            && let Some(first) = copies.get(id)
        {
            *id = *first;
        }
    });
    pdf.prune_objects();
}
