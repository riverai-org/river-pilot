//! Prints a brief to PDF with the system's own web view.
//!
//! The window builds the page (`briefPdf.ts`): one self-contained HTML
//! document with its images inside it. It loads in a hidden window as an HTML
//! brief does in the reader, from a one-shot `river-pilot-page:` session whose
//! policy allows no script and no request, with JavaScript off. The web view
//! then prints it, with no dialog and no printer: `NSPrintOperation` on macOS,
//! `WebKitPrintOperation` on Linux, and `PrintToPdf` on Windows.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use lopdf::{Document, Object};
use parking_lot::Mutex;
use river_pilot_core::image_metadata::{colours_only, strip_image_metadata};
use tauri::{
    AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    webview::{NewWindowResponse, PageLoadEvent, PlatformWebview},
};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::page_preview::PagePreviews;

#[cfg(target_os = "linux")]
#[path = "brief_pdf_linux.rs"]
mod linux;

const LABEL: &str = "brief-pdf-";

/// How long a print may take. A web view whose process dies says nothing, so
/// without an end the user would wait for ever; a brief takes seconds.
const GIVE_UP: Duration = Duration::from_secs(600);

/// One print at a time: AppKit keeps one current print operation per thread.
static PRINTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Whether the window labelled `label` is a page being printed.
pub fn is_page(label: &str) -> bool {
    label.starts_with(LABEL)
}

/// Where the main window's web view keeps its data. On macOS and Linux a page to
/// print opens there too: on Linux, Tauri gives each such place the app's page
/// scheme once.
pub struct WebviewData(pub PathBuf);

/// A sheet of paper and the margin on each of its sides, in points.
#[derive(Clone, Copy, Debug)]
pub struct Paper {
    width: f64,
    height: f64,
    margin: f64,
}

impl Paper {
    /// `letter`, or A4 for any other name.
    pub fn named(name: &str) -> Self {
        let (width, height) = match name {
            "letter" => (612.0, 792.0),
            _ => (595.28, 841.89),
        };
        Self {
            width,
            height,
            margin: 51.0,
        }
    }
}

/// Prints the page in the request's body on the paper `x-paper` names, and
/// returns the PDF's bytes.
#[tauri::command]
pub async fn brief_pdf(
    app: AppHandle,
    request: tauri::ipc::Request<'_>,
) -> Result<tauri::ipc::Response, String> {
    let tauri::ipc::InvokeBody::Raw(page) = request.body() else {
        return Err("The page to print must be raw bytes".to_owned());
    };
    let page = std::str::from_utf8(page)
        .map_err(|error| format!("The page to print is not UTF-8: {error}"))?;
    let paper = request
        .headers()
        .get("x-paper")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    print_page(&app, page.to_owned(), Paper::named(paper))
        .await
        .map(tauri::ipc::Response::new)
        .map_err(|error| format!("Making the PDF: {error:#}"))
}

/// The PNG, JPEG, GIF or WebP in the `data:` address `url`, without the data
/// its pixels do not need, such as where a photo was taken.
#[tauri::command]
pub async fn clean_image(url: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || clean_data_url(&url))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("Preparing an image for the PDF: {error:#}"))
}

fn clean_data_url(url: &str) -> Result<String> {
    let (kind, data) = url.split_once(',').context("The image has no data")?;
    let kind = kind.to_ascii_lowercase();
    let mime = kind
        .strip_prefix("data:")
        .and_then(|kind| kind.strip_suffix(";base64"))
        .context("The image is not base64 data")?;
    let image = STANDARD.decode(data).context("Decoding the image")?;
    let clean = strip_image_metadata(&image, mime)?;
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(clean)))
}

/// The hidden window a page prints from, closed with its session however the print ends.
struct Page {
    window: WebviewWindow,
    session: String,
}

impl Drop for Page {
    fn drop(&mut self) {
        self.window.state::<PagePreviews>().close(&self.session);
        if let Err(error) = self.window.destroy() {
            tracing::error!(%error, "closing a printed brief's page");
        }
    }
}

/// Prints `html` and returns the PDF.
pub async fn print_page(app: &AppHandle, html: String, paper: Paper) -> Result<Vec<u8>> {
    let _printing = PRINTING.lock().await;
    let dir = tempfile::tempdir().context("Making a directory for the PDF")?;
    let path = dir.path().join("brief.pdf");
    let (page, loaded) = open(app, html)?;
    tokio::time::timeout(GIVE_UP, async {
        loaded.await.context("The page closed before it loaded")?;
        print(&page.window, paper, &path).await
    })
    .await
    .context("The web view never finished the PDF")??;
    let pdf = tokio::fs::read(&path)
        .await
        .context("Reading the printed PDF")?;
    if !pdf.starts_with(b"%PDF-") {
        bail!("The web view wrote no PDF");
    }
    tokio::task::spawn_blocking(move || clean_photos(pdf)).await?
}

/// `printed` with no data in its photos that their pixels do not need. A web view may copy
/// a JPEG into the PDF whole, from an image, a style or a drawing, however the page names it.
fn clean_photos(printed: Vec<u8>) -> Result<Vec<u8>> {
    let mut pdf = Document::load_mem(&printed).context("Reading the printed PDF")?;
    let mut photos = false;
    for object in pdf.objects.values_mut() {
        let Object::Stream(stream) = object else {
            continue;
        };
        let filters = if stream.dict.has(b"Filter") {
            stream
                .filters()
                .context("Reading how a picture is stored")?
        } else {
            Vec::new()
        };
        if filters == [b"DCTDecode"] {
            let clean = strip_image_metadata(&stream.content, "image/jpeg")
                .context("Taking the hidden data out of a photo")?;
            stream.set_content(clean);
            photos = true;
        } else if filters.contains(&&b"DCTDecode"[..]) || filters.contains(&&b"JPXDecode"[..]) {
            bail!("A photo is stored in a way its hidden data cannot be taken out of");
        }
    }
    // The other systems write a profile of their own making, from numbers alone.
    let profiles = cfg!(target_os = "macos") && clean_profiles(&mut pdf)?;
    if !photos && !profiles {
        return Ok(printed);
    }
    let mut clean = Vec::new();
    pdf.save_to(&mut clean)
        .context("Writing the PDF's photos")?;
    Ok(clean)
}

/// Leaves only colors in the color profiles that came with a picture, and says whether
/// there were any. macOS copies such a profile, which may name the display it was made for.
fn clean_profiles(pdf: &mut Document) -> Result<bool> {
    // What every Mac comes with says nothing of this one, and is in every PDF.
    let every_mac: Vec<Vec<u8>> = std::fs::read_dir("/System/Library/ColorSync/Profiles")
        .into_iter()
        .flatten()
        .filter_map(|file| std::fs::read(file.ok()?.path()).ok())
        .collect();
    let mut cleaned = false;
    for object in pdf.objects.values_mut() {
        // A profile is the one stream that says how many colors it has, whatever uses it.
        // In a stream of other objects, `N` is how many those are.
        let Object::Stream(stream) = object else {
            continue;
        };
        if !stream.dict.has(b"N") || stream.dict.has_type(b"ObjStm") {
            continue;
        }
        let profile = stream
            .get_plain_content()
            .context("Reading a picture's color profile")?;
        if every_mac.contains(&profile) {
            continue;
        }
        let colors = colours_only(&profile)
            .context("Taking the hidden data out of a picture's color profile")?;
        stream.set_plain_content(colors);
        stream
            .compress()
            .context("Writing a picture's color profile")?;
        cleaned = true;
    }
    Ok(cleaned)
}

/// How WebView2 starts for a page to print: as wry starts it, but finding no host
/// at all. It sends the request of a `refresh` it was told to cancel, and connects
/// for a frame the page's policy blocks. Without a proxy, Windows looks none up either.
const NO_HOSTS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
    --no-proxy-server --host-resolver-rules=\"MAP * ~NOTFOUND\"";

/// Opens `html` in a window that is never shown; the receiver hears once it has loaded.
fn open(app: &AppHandle, html: String) -> Result<(Page, oneshot::Receiver<()>)> {
    let opened = app
        .state::<PagePreviews>()
        .open_with_images(html, None, None, false, false, None);
    let url = tauri::Url::parse(&opened.url).context("Reading the page's address")?;
    let (page, wanted) = (url.clone(), url.clone());
    let (send, loaded) = oneshot::channel();
    let send = Mutex::new(Some(send));
    let label = format!("{LABEL}{}", Uuid::new_v4().simple());
    let mut builder = WebviewWindowBuilder::new(app, label, WebviewUrl::External(url))
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        .decorations(false)
        .disable_javascript()
        .additional_browser_args(NO_HOSTS)
        .on_navigation(move |to| *to == page)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_page_load(move |_, load| {
            if matches!(load.event(), PageLoadEvent::Finished)
                && *load.url() == wanted
                && let Some(send) = send.lock().take()
            {
                let _ = send.send(());
            }
        });
    if let Some(data) = app.try_state::<WebviewData>() {
        // WebView2 wants a place of its own for each way it starts.
        builder = builder.data_directory(if cfg!(windows) {
            data.0.join("print")
        } else {
            data.0.clone()
        });
    }
    // On Linux a private page would get a context of its own, without the scheme.
    if cfg!(not(target_os = "linux")) {
        builder = builder.incognito(true);
    }
    let session = opened.session;
    match builder.build() {
        Ok(window) => Ok((Page { window, session }, loaded)),
        Err(error) => {
            app.state::<PagePreviews>().close(&session);
            Err(error).context("Opening the page to print")
        }
    }
}

/// Tells the task waiting for a print how it ended; only the first word counts.
struct Done(Mutex<Option<oneshot::Sender<Result<()>>>>);

impl Done {
    fn tell(&self, result: Result<()>) {
        if let Some(send) = self.0.lock().take() {
            let _ = send.send(result);
        }
    }
}

/// Runs `start` with the page's web view on the main thread, then waits for
/// the word it leaves on `Done`.
async fn on_web_view(
    window: &WebviewWindow,
    start: impl FnOnce(PlatformWebview, Done) + Send + 'static,
) -> Result<()> {
    let (send, done) = oneshot::channel();
    window
        .with_webview(move |webview| start(webview, Done(Mutex::new(Some(send)))))
        .context("Reaching the page to print")?;
    done.await.context("The page closed before it printed")?
}

#[cfg(target_os = "linux")]
async fn print(window: &WebviewWindow, paper: Paper, path: &Path) -> Result<()> {
    linux::print(window, paper, path).await
}

#[cfg(target_os = "macos")]
async fn print(window: &WebviewWindow, paper: Paper, path: &Path) -> Result<()> {
    let path = path.to_owned();
    on_web_view(window, move |webview, done| {
        macos::print(&webview, paper, &path, done);
    })
    .await
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{ffi::c_void, path::Path};

    use objc2::{
        DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
        rc::Retained,
        runtime::{NSObject, ProtocolObject},
        sel,
    };
    use objc2_app_kit::{
        NSPrintInfo, NSPrintJobSavingURL, NSPrintOperation, NSPrintSaveJob, NSWindow,
    };
    use objc2_foundation::{NSSize, NSString, NSURL};
    use objc2_web_kit::WKWebView;
    use tauri::webview::PlatformWebview;

    use super::{Done, Paper};

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and no custom Drop.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RiverPilotBriefPrintDelegate"]
        #[ivars = Done]
        struct Delegate;

        impl Delegate {
            #[unsafe(method(printOperationDidRun:success:contextInfo:))]
            fn did_run(&self, _operation: &NSPrintOperation, success: bool, context: *mut c_void) {
                self.ivars().tell(if success {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("macOS could not print the page"))
                });
                // SAFETY: `print` passed this object's own retain as the context, and
                // AppKit calls this once. It is let go after this call, which still
                // runs on the object.
                let held = unsafe { Retained::from_raw(context.cast::<Self>()) };
                held.map(Retained::autorelease_ptr);
            }
        }
    );

    /// Saves the page as a PDF at `path`. The operation must run modal for a
    /// window, even a hidden one: WebKit lays pages out in another process, and
    /// a plain `runOperation` prints before they are ready.
    pub fn print(webview: &PlatformWebview, paper: Paper, path: &Path, done: Done) {
        // SAFETY: `with_webview` runs on the main thread, and hands over the page's
        // live `WKWebView` and `NSWindow`.
        let (mtm, view, window) = unsafe {
            (
                MainThreadMarker::new_unchecked(),
                &*webview.inner().cast::<WKWebView>(),
                &*webview.ns_window().cast::<NSWindow>(),
            )
        };
        let info = NSPrintInfo::new();
        info.setPaperSize(NSSize::new(paper.width, paper.height));
        info.setTopMargin(paper.margin);
        info.setBottomMargin(paper.margin);
        info.setLeftMargin(paper.margin);
        info.setRightMargin(paper.margin);
        info.setHorizontallyCentered(false);
        info.setVerticallyCentered(false);
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: Both are AppKit's own constants, and the key takes an NSURL.
        unsafe {
            info.setJobDisposition(NSPrintSaveJob);
            info.dictionary()
                .setObject_forKey(&url, ProtocolObject::from_ref(NSPrintJobSavingURL));
        }
        let delegate = Delegate::alloc(mtm).set_ivars(done);
        // SAFETY: NSObject's `init` takes nothing and returns the object.
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        // SAFETY: Called on the main thread with live objects. The delegate has the
        // selector, and holds itself until AppKit calls it.
        unsafe {
            let operation = view.printOperationWithPrintInfo(&info);
            operation.setShowsPrintPanel(false);
            operation.setShowsProgressPanel(false);
            // WebKit gives its printing view no size, and AppKit prints nothing without one.
            if let Some(pages) = operation.view() {
                pages.setFrame(view.bounds());
            }
            operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
                window,
                Some(&delegate),
                Some(sel!(printOperationDidRun:success:contextInfo:)),
                Retained::into_raw(delegate.clone()).cast(),
            );
        }
    }
}

#[cfg(target_os = "windows")]
async fn print(window: &WebviewWindow, paper: Paper, path: &Path) -> Result<()> {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::{ICoreWebView2_7, ICoreWebView2Environment6},
        PrintToPdfCompletedHandler,
    };
    use windows_core::{HSTRING, Interface};

    /// WebKit prints a CSS pixel as 0.8 pt and WebView2 as 0.75 pt: with this,
    /// a brief's text is the same size from either.
    const SCALE: f64 = 0.8 / 0.75;
    const POINTS_PER_INCH: f64 = 72.0;

    let path = HSTRING::from(path);
    on_web_view(window, move |webview, done| {
        let done = std::sync::Arc::new(done);
        let told = done.clone();
        let handler = PrintToPdfCompletedHandler::create(Box::new(move |result, printed| {
            told.tell(match result {
                Ok(()) if printed => Ok(()),
                Ok(()) => Err(anyhow::anyhow!("WebView2 could not print the page")),
                Err(error) => Err(error.into()),
            });
            Ok(())
        }));
        // SAFETY: `with_webview` runs on the UI thread that owns these live COM objects.
        let started = unsafe {
            (|| -> windows_core::Result<()> {
                let settings = webview
                    .environment()
                    .cast::<ICoreWebView2Environment6>()?
                    .CreatePrintSettings()?;
                settings.SetPageWidth(paper.width / POINTS_PER_INCH)?;
                settings.SetPageHeight(paper.height / POINTS_PER_INCH)?;
                settings.SetMarginTop(paper.margin / POINTS_PER_INCH)?;
                settings.SetMarginBottom(paper.margin / POINTS_PER_INCH)?;
                settings.SetMarginLeft(paper.margin / POINTS_PER_INCH)?;
                settings.SetMarginRight(paper.margin / POINTS_PER_INCH)?;
                settings.SetScaleFactor(SCALE)?;
                settings.SetShouldPrintBackgrounds(true)?;
                settings.SetShouldPrintHeaderAndFooter(false)?;
                webview
                    .controller()
                    .CoreWebView2()?
                    .cast::<ICoreWebView2_7>()?
                    .PrintToPdf(&path, &settings, &handler)
            })()
        };
        if let Err(error) = started {
            done.tell(Err(error.into()));
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use lopdf::{Dictionary, Stream, dictionary};

    use super::*;

    #[test]
    fn a_cleaned_image_keeps_only_its_picture() {
        let picture = include_bytes!("../tests/fixtures/brief-pdf-small.png");
        let taken = [picture.as_slice(), b"taken at home"].concat();
        let url = format!("data:image/png;base64,{}", STANDARD.encode(taken));
        let clean = format!("data:image/png;base64,{}", STANDARD.encode(picture));
        assert_eq!(clean_data_url(&url).unwrap(), clean);
        let shouted = url.replace("data:image/png;base64", "DATA:image/PNG;BASE64");
        assert_eq!(clean_data_url(&shouted).unwrap(), clean);
        for unreadable in ["data:image/png;base64,cGhvdG8=", "data:image/png,photo"] {
            assert!(clean_data_url(unreadable).is_err(), "{unreadable}");
        }
    }

    #[test]
    fn a_photo_in_a_pdf_keeps_only_its_picture() {
        let photo = include_bytes!("../tests/fixtures/brief-pdf-photo.jpg").as_slice();
        // A comment may hold the word that ends a photo's place in the file.
        let said = b"\nendstream\nendobj\nTaken at home";
        let length = u16::try_from(said.len() + 2).unwrap().to_be_bytes();
        let commented = [&photo[..2], b"\xff\xfe", &length, said, &photo[2..]].concat();
        let with = |filter: Vec<Object>, photo: &[u8]| {
            let mut pdf = Document::with_version("1.4");
            let photo = Stream::new(dictionary! { "Filter" => filter }, photo.to_vec());
            let photo = pdf.add_object(photo);
            let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Photo" => photo });
            pdf.trailer.set("Root", catalog);
            let mut file = Vec::new();
            pdf.save_to(&mut file).unwrap();
            file
        };
        let clean =
            Document::load_mem(&clean_photos(with(vec!["DCTDecode".into()], &commented)).unwrap())
                .unwrap();
        let kept: Vec<&[u8]> = clean
            .objects
            .values()
            .filter_map(|object| Some(object.as_stream().ok()?.content.as_slice()))
            .filter(|content| content.starts_with(b"\xff\xd8\xff"))
            .collect();
        assert_eq!(kept, [strip_image_metadata(photo, "image/jpeg").unwrap()]);
        let cut_short = &photo[..photo.len() / 2];
        assert!(clean_photos(with(vec!["DCTDecode".into()], cut_short)).is_err());
        let wrapped = vec!["FlateDecode".into(), "DCTDecode".into()];
        assert!(clean_photos(with(wrapped, photo)).is_err());
        assert!(clean_photos(with(vec!["JPXDecode".into()], b"JPEG 2000")).is_err());
        // Pixels that begin as a JPEG does are not one.
        let without = with(vec![], b"\xff\xd8\xff");
        assert_eq!(clean_photos(without.clone()).unwrap(), without);
    }

    #[test]
    fn a_color_profile_in_a_pdf_keeps_only_its_colors() {
        let profile = include_bytes!("../tests/fixtures/brief-pdf-display.icc").as_slice();
        let with = |dict: Dictionary, content: &[u8]| {
            let mut stream = Stream::new(dict, content.to_vec());
            stream.compress().unwrap();
            let mut pdf = Document::with_version("1.4");
            // Nothing in the PDF uses it, and it is saved all the same.
            let id = pdf.add_object(stream);
            (pdf, id)
        };
        let content = |pdf: &Document, id| {
            let stream = pdf.get_object(id).unwrap().as_stream().unwrap();
            stream.get_plain_content().unwrap()
        };
        let (mut pdf, id) = with(dictionary! { "N" => 3 }, profile);
        assert!(clean_profiles(&mut pdf).unwrap());
        assert_eq!(content(&pdf, id), colours_only(profile).unwrap());
        let (mut pdf, _) = with(dictionary! { "N" => 3 }, b"Not a profile");
        assert!(clean_profiles(&mut pdf).is_err());
        for dict in [dictionary! {}, dictionary! { "Type" => "ObjStm", "N" => 1 }] {
            let (mut pdf, id) = with(dict, b"Not a profile");
            assert!(!clean_profiles(&mut pdf).unwrap());
            assert_eq!(content(&pdf, id), b"Not a profile");
        }
    }
}
