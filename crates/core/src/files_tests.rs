use std::{
    path::Path,
    sync::{Arc, Barrier, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::Digest;

use crate::files::{
    Change, Files, PathKind, Preview, Save, classify_path, git_scan_with_budget_for_test,
    is_safe_workspace_rel_path_for_test, list_workspace_files, list_workspace_files_cached,
    list_workspace_files_with_budget_for_test, open_image, path_hash, read_image,
    resolve_workspace_basenames,
};

#[test]
fn path_classification_does_not_open_non_files() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    fs_err::write(root.path().join("file.txt"), "content")?;
    fs_err::create_dir(root.path().join("directory"))?;
    for (name, kind) in [
        ("file.txt", PathKind::File),
        ("directory", PathKind::Directory),
        ("missing", PathKind::Missing),
    ] {
        let absolute = root.path().join(name);
        let absolute = absolute.to_str().context("absolute path")?;
        for requested in [name, absolute] {
            let info = classify_path(requested, cwd)?;
            assert_eq!(info.kind, kind);
            assert_eq!(info.path, absolute);
        }
    }
    let socket_path = root.path().join("socket");
    let socket = std::os::unix::net::UnixListener::bind(&socket_path)?;
    assert_eq!(classify_path("socket", cwd)?.kind, PathKind::Other);
    drop(socket);
    fs_err::os::unix::fs::symlink(root.path().join("directory"), root.path().join("link"))?;
    assert_eq!(classify_path("link", cwd)?.kind, PathKind::Directory);
    fs_err::os::unix::fs::symlink(root.path().join("missing"), root.path().join("broken"))?;
    assert_eq!(classify_path("broken", cwd)?.kind, PathKind::Missing);
    assert!(classify_path("file.txt/child", cwd).is_err());
    Ok(())
}

#[test]
fn a_path_hash_streams_any_size_of_regular_file_and_nothing_else() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = |name: &str| root.path().join(name);
    let hash = |name: &str| path_hash(&path(name), &Default::default());
    fs_err::write(path("same.txt"), "content")?;
    fs_err::write(path("copy.txt"), "content")?;
    fs_err::write(path("other.txt"), "contents")?;
    let same = hash("same.txt").context("a regular file's hash")?;
    assert_eq!(same, sha256(b"content"));
    assert_eq!(hash("copy.txt"), Some(same.clone()));
    assert_ne!(hash("other.txt"), Some(same));
    // Past the 2 MiB a preview reads, and past the 64 KiB buffer many times.
    let large = vec![b'x'; 5 * 1024 * 1024 + 7];
    fs_err::write(path("large.bin"), &large)?;
    assert_eq!(hash("large.bin"), Some(sha256(&large)));
    fs_err::create_dir(path("directory"))?;
    assert_eq!(hash("directory"), None);
    assert_eq!(hash("missing"), None);
    // An empty file reads as a procfs pseudo-file does: no hash.
    fs_err::write(path("empty"), "")?;
    assert_eq!(hash("empty"), None);
    // A FIFO with no writer would hold a blocking open for ever.
    assert!(
        std::process::Command::new("mkfifo")
            .arg(path("fifo"))
            .status()?
            .success()
    );
    assert_eq!(hash("fifo"), None);
    assert_eq!(
        path_hash(Path::new("/dev/zero"), &Default::default()),
        None,
        "a device"
    );
    if cfg!(target_os = "linux") {
        assert_eq!(
            path_hash(Path::new("/proc/self/status"), &Default::default()),
            None,
            "procfs"
        );
    }
    // Classification answers without one: a window asks for it apart.
    let classified =
        serde_json::to_value(classify_path("same.txt", root.path().to_str().unwrap())?)?;
    assert!(classified.get("hash").is_none(), "{classified}");
    Ok(())
}

/// A window cancels a hash it no longer needs, and a caller that goes away
/// cancels its own: either stops the read at its next buffer, and leaves
/// nothing behind. A cancel that finds no hash keeps nothing.
#[tokio::test]
async fn a_canceled_path_hash_stops_and_leaves_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("large.bin");
    fs_err::write(&path, vec![b'x'; 1024 * 1024])?;
    let canceled = std::sync::atomic::AtomicBool::new(true);
    assert_eq!(
        path_hash(&path, &canceled),
        None,
        "canceled before a buffer"
    );

    let client = crate::session::Watches::default();
    let id = Some(client.id());
    let hashing = crate::files::start_hash(id, Some("call-1".into()));
    assert_eq!(crate::files::hashes_of(client.id()), 1);
    // The call takes up the hash registered as its line was read.
    let taken = crate::files::start_hash(id, Some("call-1".into()));
    assert_eq!(crate::files::hashes_of(client.id()), 1);
    assert!(crate::files::cancel_path_hash(id, "call-1"));
    assert!(hashing.is_canceled() && taken.is_canceled());
    drop(taken);
    assert_eq!(crate::files::hashes_of(client.id()), 1, "its registrar's");
    drop(hashing);
    assert_eq!(
        crate::files::hashes_of(client.id()),
        0,
        "it leaves as it ends"
    );

    let caller = crate::files::start_hash(None, None);
    let canceled = caller.canceled();
    drop(caller);
    assert!(
        canceled.load(std::sync::atomic::Ordering::Relaxed),
        "a caller gone"
    );

    // A cancel after its hash ended, or for one that never ran here, finds
    // nothing and keeps nothing; another client's hash of the same name is
    // not its to cancel.
    let (_root, core) = crate::session_tests::core()?;
    let other = crate::session::Watches::default();
    let cancel = |call: &str| crate::session::Request::CancelPathHash {
        call: call.into(),
        host: None,
    };
    let hash = |call: &str| -> Result<crate::session::Request> {
        Ok(crate::session::Request::PathHash {
            path: path.to_str().context("path")?.into(),
            cwd: "/".into(),
            host: None,
            call: Some(call.into()),
        })
    };
    let ask = |request, watches| {
        crate::session::handle_in(&core, crate::action::Actor::User, request, Some(watches))
    };
    let whole = sha256(&vec![b'x'; 1024 * 1024]);
    assert_eq!(
        ask(cancel("call-3"), &client).await?,
        json!({"canceled": false})
    );
    assert_eq!(crate::files::hashes_of(client.id()), 0, "nothing kept");
    assert_eq!(ask(hash("call-3")?, &client).await?["hash"], json!(whole));
    assert_eq!(
        ask(cancel("call-3"), &client).await?,
        json!({"canceled": false}),
        "too late"
    );
    let other_hash = crate::files::start_hash(Some(other.id()), Some("call-4".into()));
    assert!(!crate::files::cancel_path_hash(id, "call-4"));
    assert!(!other_hash.is_canceled(), "another client's");
    drop(other_hash);
    assert_eq!(crate::files::hashes_of(client.id()), 0);
    assert_eq!(crate::files::hashes_of(other.id()), 0);
    Ok(())
}

/// A hash whose caller goes away while its file is being read stops at
/// once: the read is told to stop as the call is dropped, not when it ends.
#[tokio::test]
async fn a_path_hash_dropped_mid_read_stops_its_read() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("huge.bin");
    // Sparse: a gigabyte to read, none of it on disk.
    fs_err::File::create(&path)?.set_len(1 << 30)?;
    let client = crate::session::Watches::default();
    let hashing = crate::files::start_hash(Some(client.id()), Some("call-5".into()));
    let canceled = hashing.canceled();
    let mut call = Box::pin(crate::files::path_hash_on(
        path.to_str().context("path")?.into(),
        "/".into(),
        hashing,
    ));
    assert!(
        tokio::time::timeout(Duration::ZERO, &mut call)
            .await
            .is_err(),
        "the read is under way"
    );
    drop(call);
    assert!(
        canceled.load(std::sync::atomic::Ordering::Relaxed),
        "the read was told to stop as its call went"
    );
    assert_eq!(
        crate::files::hashes_of(client.id()),
        0,
        "and leaves nothing"
    );
    // The blocking read holds the only other handle on the flag besides the
    // registry's, which went with the call, and lets go of it as it stops.
    tokio::time::timeout(Duration::from_secs(30), async {
        while Arc::strong_count(&canceled) > 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .context("the blocking read never stopped")?;
    Ok(())
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

/// The review's reproductions, each answered with the hash of the file as
/// it is at the call: a link pointed at another file of the same length and
/// modification time, a file rewritten in place with its modification time
/// put back, one replaced by another renamed over it, and one written
/// through a shared memory mapping, which can leave every field of its
/// metadata as it was.
#[tokio::test]
async fn a_path_hash_is_of_the_file_as_it_is_at_the_call() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?.to_owned();
    let hash = |name: &str| {
        crate::files::path_hash_on(
            name.into(),
            cwd.clone(),
            crate::files::start_hash(None, None),
        )
    };
    let put_back = |name: &str, modified: std::time::SystemTime| -> Result<()> {
        std::fs::File::options()
            .write(true)
            .open(root.path().join(name))?
            .set_modified(modified)?;
        Ok(())
    };
    fs_err::write(root.path().join("old"), "old!")?;
    fs_err::write(root.path().join("new"), "new!")?;
    let modified = fs_err::metadata(root.path().join("old"))?.modified()?;
    put_back("new", modified)?;
    std::os::unix::fs::symlink(root.path().join("old"), root.path().join("current"))?;
    assert_eq!(hash("current").await?, Some(sha256(b"old!")));
    fs_err::remove_file(root.path().join("current"))?;
    std::os::unix::fs::symlink(root.path().join("new"), root.path().join("current"))?;
    assert_eq!(
        hash("current").await?,
        Some(sha256(b"new!")),
        "a retargeted link"
    );

    fs_err::write(root.path().join("old"), "two!")?;
    put_back("old", modified)?;
    assert_eq!(
        hash("old").await?,
        Some(sha256(b"two!")),
        "rewritten, time put back"
    );
    fs_err::write(root.path().join("replacement"), "new?")?;
    put_back("replacement", modified)?;
    fs_err::rename(root.path().join("replacement"), root.path().join("old"))?;
    assert_eq!(
        hash("old").await?,
        Some(sha256(b"new?")),
        "replaced by a rename"
    );

    let mapped = root.path().join("mapped");
    fs_err::write(&mapped, "one!")?;
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&mapped)?;
    // SAFETY: a fresh shared mapping of this test's own 4-byte file, written
    // only through `bytes` and unmapped before the file is closed.
    let bytes = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            std::os::fd::AsRawFd::as_raw_fd(&file),
            0,
        )
    };
    assert_ne!(bytes, libc::MAP_FAILED);
    // SAFETY: `bytes` maps 4 writable bytes of `file`.
    let write = |text: &[u8; 4]| unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), bytes.cast::<u8>(), 4)
    };
    write(b"one!");
    assert_eq!(hash("mapped").await?, Some(sha256(b"one!")));
    write(b"two!");
    let after = hash("mapped").await;
    // SAFETY: unmaps the mapping made above, once, before `file` closes.
    assert_eq!(unsafe { libc::munmap(bytes, 4) }, 0);
    assert_eq!(after?, Some(sha256(b"two!")), "written through a mapping");
    Ok(())
}

#[test]
fn tilde_paths_name_this_daemons_home_not_the_workspace() -> Result<()> {
    let home = std::path::absolute(std::env::var("HOME")?)?;
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let info = classify_path("~", cwd)?;
    assert_eq!(info.kind, PathKind::Directory);
    assert_eq!(std::path::Path::new(&info.path), home);
    let name = format!("river-pilot-no-such-file-{}", uuid::Uuid::new_v4());
    let info = classify_path(&format!("~/{name}"), cwd)?;
    assert_eq!(info.kind, PathKind::Missing);
    assert_eq!(std::path::Path::new(&info.path), home.join(&name));
    // Opening resolves the same way: the missing file is looked for in the home.
    let error = Files::default()
        .preview(&format!("~/{name}"), cwd)
        .expect_err("no such file")
        .to_string();
    assert!(
        error.contains(&*home.join(&name).to_string_lossy()),
        "{error}"
    );
    // A name that only begins with a tilde stays in the workspace.
    let info = classify_path(&format!("~{name}"), cwd)?;
    assert_eq!(
        std::path::Path::new(&info.path),
        root.path().join(format!("~{name}"))
    );
    Ok(())
}

#[tokio::test]
async fn image_signatures_select_previews_and_data_urls_regardless_of_extension() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let files = Files::default();
    for (index, (bytes, mime)) in [
        (b"\x89PNG\r\n\x1a\n".as_slice(), "image/png"),
        (b"\xff\xd8\xff\xe0", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"RIFF\x04\x00\x00\x00WEBP", "image/webp"),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("image-{index}.txt");
        fs_err::write(root.path().join(&name), bytes)?;
        let resolved = fs_err::canonicalize(root.path().join(&name))?;
        let resolved = resolved.to_str().context("image path")?;
        for requested in [name.as_str(), resolved] {
            let preview = files.preview(requested, cwd)?;
            assert_eq!(
                serde_json::to_value(preview)?,
                json!({"kind": "image", "path": resolved})
            );
            let image = read_image(requested.into(), cwd.into()).await?;
            assert_eq!(image.path, resolved);
            let encoded = image
                .url
                .strip_prefix(&format!("data:{mime};base64,"))
                .context("image data URL")?;
            assert_eq!(STANDARD.decode(encoded)?, bytes);
            assert!(
                files
                    .read(requested, cwd)
                    .unwrap_err()
                    .to_string()
                    .contains("image, not editable text")
            );
            assert_eq!(
                serde_json::to_value(&image)?,
                json!({"path": resolved, "url": image.url})
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn image_reads_reject_non_images_and_incomplete_signatures() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    for bytes in [
        b"".as_slice(),
        b"plain text",
        b"<html><body><svg></svg></body></html>",
        b"<?xml version=\"1.0\"?><root><svg/></root>",
        b"<svgs/>",
        b"<!-- unterminated <svg/>",
        b"<svg\0 />",
        b"\x89PNG\r\n\x1a",
        b"\xff\xd8",
        b"GIF89",
        b"RIFF\x04\x00\x00\x00WAVE",
        b"RIFF\x04\x00\x00\x00WEB",
        b"data\0payload",
    ] {
        fs_err::write(root.path().join("fake.png"), bytes)?;
        let error = read_image("fake.png".into(), cwd.into()).await.unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("not a supported PNG, JPEG, GIF, WebP, or SVG image"),
            "{message}"
        );
        assert!(message.contains("fake.png"), "{message}");
        assert!(!matches!(
            Files::default().preview("fake.png", cwd)?,
            Preview::Image { .. }
        ));
    }
    Ok(())
}

#[tokio::test]
async fn svg_documents_read_as_images_but_stay_editable_text() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let files = Files::default();
    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 8 8\"><rect width=\"8\" height=\"8\"/></svg>";
    for (name, content) in [
        ("plain.svg", svg.to_owned()),
        (
            "declared.svg",
            format!("\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{svg}\n"),
        ),
        (
            "commented.txt",
            format!(
                "<!-- chart -->\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"svg11.dtd\">\n{svg}"
            ),
        ),
        ("bare.svg", "<svg/>".to_owned()),
        (
            "upper.svg",
            "<SVG xmlns=\"http://www.w3.org/2000/svg\"/>".to_owned(),
        ),
        (
            "internal-subset.svg",
            format!("<!DOCTYPE svg [ <!ENTITY title \"Chart\"> ]>\n{svg}"),
        ),
        (
            "long-comment.svg",
            format!("<!-- {} -->\n{svg}", "x".repeat(5000)),
        ),
        (
            "utf8-boundary.svg",
            format!("{svg}<!-- {}é -->", "a".repeat(16384 - svg.len() - 6)),
        ),
    ] {
        fs_err::write(root.path().join(name), &content)?;
        let image = read_image(name.into(), cwd.into()).await?;
        let encoded = image
            .url
            .strip_prefix("data:image/svg+xml;base64,")
            .with_context(|| format!("{name} data URL: {}", image.url))?;
        assert_eq!(STANDARD.decode(encoded)?, content.as_bytes());
        // The source stays an editable text document in the workspace pane.
        assert!(
            matches!(files.preview(name, cwd)?, Preview::Text { .. }),
            "{name}"
        );
        assert_eq!(files.read(name, cwd)?.content, content);
    }
    Ok(())
}

#[test]
fn an_html_page_past_the_editor_limit_is_read_but_never_written() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let files = Files::default();
    let large = "a".repeat(2 * 1024 * 1024 + 1);
    for name in ["page.html", "page.HTM"] {
        fs_err::write(root.path().join(name), &large)?;
        assert!(
            matches!(files.preview(name, cwd)?, Preview::Text { .. }),
            "{name}"
        );
        let page = files.read(name, cwd)?;
        assert_eq!(page.content.len(), large.len());
        let edited = format!("{large}b");
        assert!(files.write(name, cwd, edited, &page.hash).is_err());
        // A name under which it could not be read again is refused before it moves.
        assert!(files.rename(name, cwd, "page.md").is_err());
        assert!(!root.path().join("page.md").exists());
        assert_eq!(files.read(name, cwd)?.hash, page.hash);
    }
    files.rename("page.html", cwd, "renamed.html")?;
    for (name, limit, message) in [
        ("notes.md", 2 * 1024 * 1024, "2 MiB"),
        ("huge.html", 64 * 1024 * 1024, "64 MiB"),
    ] {
        fs_err::File::create(root.path().join(name))?.set_len(limit + 1)?;
        assert!(
            matches!(files.preview(name, cwd)?, Preview::TooLarge { .. }),
            "{name}"
        );
        let error = files.read(name, cwd).unwrap_err().to_string();
        assert!(error.contains(message), "{error}");
    }
    Ok(())
}

#[tokio::test]
async fn images_above_the_text_limit_are_bounded_at_twenty_mib() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let path = root.path().join("large.png");
    for size in [2 * 1024 * 1024 + 1, 20 * 1024 * 1024, 20 * 1024 * 1024 + 1] {
        fs_err::write(&path, b"\x89PNG\r\n\x1a\n")?;
        fs_err::OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_len(size)?;
        assert!(matches!(
            Files::default().preview("large.png", cwd)?,
            Preview::Image { .. }
        ));
        let result = read_image("large.png".into(), cwd.into()).await;
        if size <= 20 * 1024 * 1024 {
            let image = result?;
            let encoded = image
                .url
                .strip_prefix("data:image/png;base64,")
                .context("PNG data URL")?;
            assert_eq!(STANDARD.decode(encoded)?.len() as u64, size);
        } else {
            let message = format!("{:#}", result.unwrap_err());
            assert!(message.contains("20 MiB"), "{message}");
            assert!(message.contains("large.png"), "{message}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn image_reads_reject_missing_paths_and_directories() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    for requested in ["missing.png", ".", "https://example.com/image.png"] {
        let message = format!(
            "{:#}",
            read_image(requested.into(), cwd.into()).await.unwrap_err()
        );
        assert!(message.contains(requested), "{message}");
        assert!(message.contains(cwd), "{message}");
    }
    Ok(())
}

#[cfg(unix)]
/// A desktop that records the paths it was asked to open.
#[derive(Default)]
struct Opened(parking_lot::Mutex<Vec<std::path::PathBuf>>);

impl crate::app::Platform for Opened {
    fn show_notification(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&crate::notify::NotificationTarget>,
    ) {
    }

    fn set_badge(&self, _: Option<i64>) {}

    fn keep_awake(&self, _: bool, _: bool) {}

    fn open_url(&self, url: &str) -> Result<()> {
        anyhow::bail!("No browser to open {url} in")
    }

    fn open_path(&self, path: &std::path::Path) -> Result<()> {
        self.0.lock().push(path.to_owned());
        Ok(())
    }

    fn is_focused(&self) -> bool {
        true
    }

    fn window_focused(&self) -> bool {
        true
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest of a picture";

#[test]
fn an_image_named_as_one_opens_as_the_file_its_path_leads_to() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let here = fs_err::canonicalize(root.path())?;
    fs_err::create_dir(root.path().join("out"))?;
    fs_err::write(root.path().join("out/chart.png"), PNG)?;
    fs_err::write(root.path().join("Photo.JPG"), b"\xff\xd8\xff\xe0 jpeg")?;
    // A PNG saved under a JPEG's name is still a picture named as one.
    fs_err::write(root.path().join("mislabelled.jpeg"), PNG)?;
    std::os::unix::fs::symlink("out/chart.png", root.path().join("latest.png"))?;
    let desktop = Opened::default();
    let absolute = here.join("Photo.JPG");
    for path in [
        "out/chart.png",
        absolute.to_str().context("absolute path")?,
        "mislabelled.jpeg",
        "latest.png",
    ] {
        open_image(&desktop, path, cwd)?;
    }
    assert_eq!(
        *desktop.0.lock(),
        [
            here.join("out/chart.png"),
            here.join("Photo.JPG"),
            here.join("mislabelled.jpeg"),
            // The file the link leads to, under its own name.
            here.join("out/chart.png"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn open_image_rejects_svg_while_accepting_png_and_inline_svg_preview() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let here = fs_err::canonicalize(root.path())?;
    let svg = "<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
    fs_err::write(root.path().join("diagram.svg"), svg)?;
    fs_err::write(root.path().join("Diagram.SVG"), svg)?;
    fs_err::write(root.path().join("disguised.png"), svg)?;
    fs_err::write(root.path().join("chart.png"), PNG)?;
    std::os::unix::fs::symlink("diagram.svg", root.path().join("linked.png"))?;

    let desktop = Opened::default();
    for path in ["diagram.svg", "Diagram.SVG", "linked.png"] {
        let error = format!(
            "{:#}",
            open_image(&desktop, path, cwd).expect_err("SVG must not open externally")
        );
        assert!(
            error.contains("SVG") && error.contains("externally"),
            "{path}: {error}"
        );
    }
    let disguised_error = format!(
        "{:#}",
        open_image(&desktop, "disguised.png", cwd)
            .expect_err("SVG bytes under .png must not open externally")
    );
    assert!(
        disguised_error.contains("not a supported"),
        "{disguised_error}"
    );

    open_image(&desktop, "chart.png", cwd)?;
    assert_eq!(*desktop.0.lock(), [here.join("chart.png")]);

    // Inline `<img>` preview still supports SVG.
    let inline = read_image("diagram.svg".into(), cwd.into()).await?;
    assert!(inline.url.starts_with("data:image/svg+xml;base64,"));
    Ok(())
}

#[test]
fn a_path_that_does_not_lead_to_an_image_named_as_one_is_not_opened() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    // A script that begins like a PNG: a preview shows it, the system
    // would run it.
    let script = [PNG, b"\necho run\n"].concat();
    fs_err::write(root.path().join("payload.command"), &script)?;
    fs_err::write(root.path().join("payload"), &script)?;
    // The same script behind a link named as an image.
    std::os::unix::fs::symlink("payload.command", root.path().join("chart.png"))?;
    // Named as an image and holding none.
    fs_err::write(root.path().join("notes.png"), "#!/bin/sh\necho run\n")?;
    fs_err::write(root.path().join("page.svg"), "<html><svg/></html>")?;
    fs_err::write(root.path().join("empty.gif"), "")?;
    fs_err::create_dir(root.path().join("folder.png"))?;
    let desktop = Opened::default();
    for (path, why) in [
        ("payload.command", "not named as"),
        ("payload", "not named as"),
        ("chart.png", "not named as"),
        ("notes.png", "not a supported"),
        ("page.svg", "SVG files are not opened externally"),
        ("empty.gif", "not a supported"),
        ("folder.png", "not a regular file"),
        ("missing.png", "no such file"),
    ] {
        let error = format!(
            "{:#}",
            open_image(&desktop, path, cwd).expect_err("nothing to open")
        );
        assert!(error.contains(why), "{path}: {error}");
    }
    assert!(desktop.0.lock().is_empty(), "{:?}", desktop.0.lock());
    Ok(())
}

#[tokio::test]
async fn image_reads_resolve_file_symlinks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    fs_err::write(root.path().join("image.png"), b"\x89PNG\r\n\x1a\n")?;
    std::os::unix::fs::symlink("image.png", root.path().join("alias"))?;
    let image = read_image("alias".into(), cwd.into()).await?;
    assert_eq!(
        std::path::Path::new(&image.path),
        fs_err::canonicalize(root.path().join("image.png"))?
    );
    Ok(())
}

#[test]
fn previews_binary_and_oversized_files_without_treating_them_as_documents() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let files = Files::default();
    for (name, bytes) in [
        ("audio.mp3", vec![0xff, 0xfb, 0x90]),
        ("binary.txt", b"data\0payload".to_vec()),
    ] {
        fs_err::write(root.path().join(name), &bytes)?;
        let Preview::Binary { path } = files.preview(name, cwd)? else {
            anyhow::bail!("Expected a binary preview for {name}");
        };
        assert_eq!(
            std::path::Path::new(&path),
            fs_err::canonicalize(root.path().join(name))?
        );
        assert!(files.read(name, cwd).is_err());
        assert_eq!(fs_err::read(path)?, bytes);
    }
    fs_err::write(
        root.path().join("large.mp3"),
        vec![0xff; 2 * 1024 * 1024 + 1],
    )?;
    assert!(matches!(
        files.preview("large.mp3", cwd)?,
        Preview::TooLarge { .. }
    ));
    for text in ["", "日本語のメモ\n"] {
        fs_err::write(root.path().join("text.mp3"), text)?;
        let Preview::Text { document } = files.preview("text.mp3", cwd)? else {
            anyhow::bail!("Expected text to remain editable regardless of extension");
        };
        assert_eq!(document.content, text);
    }
    assert!(files.preview("missing.mp3", cwd).is_err());
    assert!(files.preview(".", cwd).is_err());
    Ok(())
}

#[tokio::test]
async fn workspace_files_obey_nested_ignores_without_a_git_repository() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs_err::create_dir_all(root.path().join("src"))?;
    fs_err::create_dir_all(root.path().join("build"))?;
    for (path, content) in [
        (".gitignore", "build/\n*.log\n"),
        ("src/.gitignore", "!keep.log\n"),
        (".env", "hidden files remain searchable"),
        ("build/generated.rs", ""),
        ("src/keep.log", ""),
        ("src/drop.log", ""),
        ("src/space name.rs", ""),
        ("src/日本語.rs", ""),
    ] {
        fs_err::write(root.path().join(path), content)?;
    }
    let paths =
        list_workspace_files(root.path().to_str().context("temporary path")?.into()).await?;
    assert_eq!(
        paths,
        [
            ".env",
            ".gitignore",
            "src/.gitignore",
            "src/keep.log",
            "src/space name.rs",
            "src/日本語.rs"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn workspace_files_exclude_git_metadata_and_use_the_requested_directory() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs_err::create_dir_all(root.path().join(".git/info"))?;
    fs_err::create_dir_all(root.path().join("src/nested/.git"))?;
    for (path, content) in [
        (".gitignore", "*.log\n"),
        (".git/info/exclude", "local.tmp\n"),
        ("outside.rs", ""),
        ("src/nested/.git/HEAD", ""),
        ("src/inside.rs", ""),
        ("src/debug.log", ""),
        ("src/local.tmp", ""),
    ] {
        fs_err::write(root.path().join(path), content)?;
    }
    let cwd = root.path().join("src");
    assert_eq!(
        list_workspace_files(cwd.to_str().context("temporary path")?.into()).await?,
        ["inside.rs"]
    );
    fs_err::remove_dir_all(cwd.join("nested/.git"))?;
    fs_err::write(cwd.join("nested/.git"), "gitdir: ../../.git")?;
    assert_eq!(
        list_workspace_files(cwd.to_str().context("temporary path")?.into()).await?,
        ["inside.rs"]
    );
    Ok(())
}

#[tokio::test]
async fn workspace_files_reject_missing_paths_and_regular_file_roots() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("missing");
    let cwd = path.to_str().context("temporary path")?.to_owned();
    assert!(list_workspace_files(cwd.clone()).await.is_err());
    fs_err::write(path, "")?;
    assert!(list_workspace_files(cwd).await.is_err());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_files_do_not_follow_directory_symlinks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    fs_err::write(outside.path().join("outside.rs"), "")?;
    std::os::unix::fs::symlink(outside.path(), root.path().join("linked"))?;
    std::os::unix::fs::symlink(root.path(), root.path().join("cycle"))?;
    fs_err::write(root.path().join("inside.rs"), "")?;
    std::os::unix::fs::symlink(root.path().join("inside.rs"), root.path().join("file.rs"))?;
    assert_eq!(
        list_workspace_files(root.path().to_str().context("temporary path")?.into()).await?,
        ["file.rs", "inside.rs"]
    );
    Ok(())
}

fn run_git_test(cwd: &Path, args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .with_context(|| format!("running git {args:?}"))?;
    anyhow::ensure!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_fast_path_respects_gitignore_subdirectories_and_worktrees()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(repo.join("src"))?;
    fs_err::create_dir_all(repo.join("ignored"))?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    for (path, content) in [
        (".gitignore", "ignored/\n*.log\n"),
        (".env", "hidden"),
        ("README.md", "# root"),
        ("ignored/skip.rs", ""),
        ("src/inside.rs", ""),
        ("src/debug.log", ""),
        ("src/space name.rs", ""),
        ("src/日本語.rs", ""),
    ] {
        fs_err::write(repo.join(path), content)?;
    }
    run_git_test(&repo, &["add", ".gitignore", "README.md", "src/inside.rs"])?;
    run_git_test(&repo, &["commit", "-m", "initial"])?;
    fs_err::write(repo.join("src/untracked.rs"), "")?;

    let listed = list_workspace_files(repo.to_str().context("temporary path")?.into()).await?;
    assert_eq!(
        listed,
        [
            ".env",
            ".gitignore",
            "README.md",
            "src/inside.rs",
            "src/space name.rs",
            "src/untracked.rs",
            "src/日本語.rs",
        ]
    );

    let sub = list_workspace_files(repo.join("src").to_str().context("sub")?.into()).await?;
    assert_eq!(
        sub,
        ["inside.rs", "space name.rs", "untracked.rs", "日本語.rs"]
    );

    // Linked git worktree (`.git` is a `gitdir:` file, not a directory).
    let wt = root.path().join("wt");
    run_git_test(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            wt.to_str().context("wt")?,
        ],
    )?;
    fs_err::write(wt.join("wt_only.rs"), "")?;
    let wt_listed = list_workspace_files(wt.to_str().context("wt")?.into()).await?;
    assert_eq!(
        wt_listed,
        [".gitignore", "README.md", "src/inside.rs", "wt_only.rs"]
    );
    Ok(())
}

#[tokio::test]
async fn workspace_files_cache_hits_and_invalidates_on_index_and_head_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    fs_err::write(repo.join("a.rs"), "fn a() {}")?;
    run_git_test(&repo, &["add", "a.rs"])?;
    run_git_test(&repo, &["commit", "-m", "initial"])?;

    let cwd = repo.to_str().context("repo")?.to_owned();
    let first = list_workspace_files_cached(cwd.clone()).await?;
    assert_eq!(first.paths(), ["a.rs"]);

    // Adding an untracked file does not touch `.git/index` or `HEAD`, so the
    // daemon cache returns the cached listing without re-scanning.
    fs_err::write(repo.join("b.rs"), "fn b() {}")?;
    let cached = list_workspace_files_cached(cwd.clone()).await?;
    assert_eq!(cached.etag, first.etag);
    assert_eq!(cached.paths(), ["a.rs"]);

    // Staging `b.rs` updates `.git/index`, immediately invalidating the cache.
    run_git_test(&repo, &["add", "b.rs"])?;
    let after_index = list_workspace_files_cached(cwd.clone()).await?;
    assert_ne!(after_index.etag, first.etag);
    assert_eq!(after_index.paths(), ["a.rs", "b.rs"]);

    // Committing updates the branch ref pointed to by `HEAD`, invalidating the
    // cache even when a new untracked file is created without staging it.
    run_git_test(&repo, &["commit", "-m", "add b"])?;
    fs_err::write(repo.join("c.rs"), "fn c() {}")?;
    let after_head = list_workspace_files_cached(cwd).await?;
    assert_ne!(after_head.etag, after_index.etag);
    assert_eq!(after_head.paths(), ["a.rs", "b.rs", "c.rs"]);
    Ok(())
}

#[tokio::test]
async fn resolve_workspace_basenames_matches_basename_index_semantics() -> Result<()> {
    for with_git in [false, true] {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        for sub in ["docs", "apps/desktop/src", "a", "b"] {
            fs_err::create_dir_all(dir.join(sub))?;
        }
        if with_git {
            run_git_test(dir, &["init", "-b", "main"])?;
        }
        for path in [
            "README.md",
            "docs/README.md",
            "apps/desktop/src/Markdown.tsx",
            "a/index.ts",
            "b/index.ts",
        ] {
            fs_err::write(dir.join(path), "")?;
        }
        if with_git {
            run_git_test(dir, &["add", "."])?;
            run_git_test(dir, &["commit", "-m", "seed"])?;
        }

        let cwd = dir.to_str().context("dir")?.to_owned();
        let resolved = resolve_workspace_basenames(
            cwd.clone(),
            vec![
                "README.md".into(),
                "Markdown.tsx".into(),
                "index.ts".into(),
                "process.env".into(),
                "a/index.ts".into(),
                String::new(),
            ],
        )
        .await?;
        assert_eq!(
            resolved.get("README.md"),
            Some(&Some("README.md".to_owned())),
            "root file must beat nested duplicate (with_git={with_git})"
        );
        assert_eq!(
            resolved.get("Markdown.tsx"),
            Some(&Some("apps/desktop/src/Markdown.tsx".to_owned())),
            "unique nested basename must resolve (with_git={with_git})"
        );
        assert_eq!(
            resolved.get("index.ts"),
            Some(&None),
            "ambiguous nested basename must resolve to None (with_git={with_git})"
        );
        assert!(
            !resolved.contains_key("process.env"),
            "missing basename must be omitted (with_git={with_git})"
        );
        assert!(
            !resolved.contains_key("a/index.ts"),
            "path with slash must be ignored (with_git={with_git})"
        );

        let empty = resolve_workspace_basenames(cwd, Vec::new()).await?;
        assert!(empty.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_filters_deleted_and_sparse_checkout_entries() -> Result<()> {
    // 1. Deleted tracked root file must not appear in listing or shadow nested match.
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(repo.join("docs"))?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    fs_err::write(repo.join("README.md"), "# root")?;
    fs_err::write(repo.join("docs/README.md"), "# docs")?;
    run_git_test(&repo, &["add", "."])?;
    run_git_test(&repo, &["commit", "-m", "seed"])?;
    // Delete README.md on disk without staging (`git rm`), before the first scan.
    fs_err::remove_file(repo.join("README.md"))?;

    let cwd = repo.to_str().context("repo")?.to_owned();
    assert_eq!(list_workspace_files(cwd.clone()).await?, ["docs/README.md"]);
    let resolved = resolve_workspace_basenames(cwd, vec!["README.md".into()]).await?;
    assert_eq!(
        resolved.get("README.md"),
        Some(&Some("docs/README.md".to_owned()))
    );

    // 2. Sparse-checkout absent entries must not appear in listing.
    let sparse_repo = root.path().join("sparse");
    fs_err::create_dir_all(sparse_repo.join("src"))?;
    fs_err::create_dir_all(sparse_repo.join("other"))?;
    run_git_test(&sparse_repo, &["init", "-b", "main"])?;
    fs_err::write(sparse_repo.join("src/kept.rs"), "")?;
    fs_err::write(sparse_repo.join("other/excluded.rs"), "")?;
    run_git_test(&sparse_repo, &["add", "."])?;
    run_git_test(&sparse_repo, &["commit", "-m", "seed"])?;
    let sparse_cwd = sparse_repo.to_str().context("sparse")?.to_owned();
    // Prime cache before enabling sparse-checkout to verify sparse-checkout invalidates it too.
    assert_eq!(
        list_workspace_files(sparse_cwd.clone()).await?,
        ["other/excluded.rs", "src/kept.rs"]
    );
    run_git_test(&sparse_repo, &["sparse-checkout", "init", "--cone"])?;
    run_git_test(&sparse_repo, &["sparse-checkout", "set", "src"])?;
    assert_eq!(list_workspace_files(sparse_cwd).await?, ["src/kept.rs"]);
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_discovers_initialized_submodule_contents_and_excludes_gitlink_dir()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let sub_origin = root.path().join("sub_origin");
    fs_err::create_dir_all(&sub_origin)?;
    run_git_test(&sub_origin, &["init", "-b", "main"])?;
    fs_err::write(sub_origin.join(".gitignore"), "*.tmp\n")?;
    fs_err::write(sub_origin.join("mod_file.rs"), "pub fn hi() {}")?;
    run_git_test(&sub_origin, &["add", "."])?;
    run_git_test(&sub_origin, &["commit", "-m", "sub init"])?;

    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    fs_err::write(repo.join("main.rs"), "fn main() {}")?;
    run_git_test(&repo, &["add", "main.rs"])?;
    run_git_test(&repo, &["commit", "-m", "root init"])?;
    run_git_test(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub_origin.to_str().context("sub_origin")?,
            "libs/sub",
        ],
    )?;
    run_git_test(&repo, &["commit", "-m", "add submodule"])?;
    // Ignored file inside the initialized submodule must stay ignored.
    fs_err::write(repo.join("libs/sub/ignored.tmp"), "")?;

    let cwd = repo.to_str().context("repo")?.to_owned();
    let listed = list_workspace_files(cwd.clone()).await?;
    assert_eq!(
        listed,
        [
            ".gitmodules",
            "libs/sub/.gitignore",
            "libs/sub/mod_file.rs",
            "main.rs",
        ]
    );
    let resolved = resolve_workspace_basenames(cwd, vec!["mod_file.rs".into()]).await?;
    assert_eq!(
        resolved.get("mod_file.rs"),
        Some(&Some("libs/sub/mod_file.rs".to_owned()))
    );
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_discovers_untracked_nested_git_repository_contents() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    fs_err::write(repo.join("root.rs"), "")?;
    run_git_test(&repo, &["add", "root.rs"])?;
    run_git_test(&repo, &["commit", "-m", "root init"])?;

    // Unignored nested repository without an indexed gitlink (`git ls-files --others`
    // emits `nested_repo/` with a trailing slash).
    let nested = repo.join("nested_repo");
    fs_err::create_dir_all(&nested)?;
    run_git_test(&nested, &["init", "-b", "main"])?;
    fs_err::write(nested.join(".gitignore"), "*.log\n")?;
    fs_err::write(nested.join("inside.rs"), "")?;
    fs_err::write(nested.join("skip.log"), "")?;
    run_git_test(&nested, &["add", ".gitignore", "inside.rs"])?;
    run_git_test(&nested, &["commit", "-m", "nested init"])?;

    let cwd = repo.to_str().context("repo")?.to_owned();
    let listed = list_workspace_files(cwd.clone()).await?;
    assert_eq!(
        listed,
        ["nested_repo/.gitignore", "nested_repo/inside.rs", "root.rs",]
    );
    let resolved = resolve_workspace_basenames(cwd, vec!["inside.rs".into()]).await?;
    assert_eq!(
        resolved.get("inside.rs"),
        Some(&Some("nested_repo/inside.rs".to_owned()))
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_files_git_rejects_candidates_beneath_symlinked_directories() -> Result<()> {
    let root = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    fs_err::write(outside.path().join("inside.rs"), "outside copy")?;
    let outside_sub = outside.path().join("sub");
    fs_err::create_dir_all(&outside_sub)?;
    run_git_test(&outside_sub, &["init", "-b", "main"])?;
    fs_err::write(outside_sub.join("secret.rs"), "secret")?;
    run_git_test(&outside_sub, &["add", "secret.rs"])?;
    run_git_test(&outside_sub, &["commit", "-m", "outside sub"])?;

    let repo = root.path().join("repo");
    fs_err::create_dir_all(repo.join("pkg"))?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    fs_err::write(repo.join("root.rs"), "")?;
    fs_err::write(repo.join("pkg/inside.rs"), "tracked copy")?;
    run_git_test(&repo, &["add", "."])?;
    run_git_test(&repo, &["commit", "-m", "seed"])?;
    run_git_test(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            outside_sub.to_str().context("outside_sub")?,
            "pkg/sub",
        ],
    )?;
    run_git_test(&repo, &["commit", "-m", "add submodule under pkg"])?;

    // Replace the tracked `pkg` directory on disk with a symlink to `outside`.
    // Cached Git entries `pkg/inside.rs` and gitlink `pkg/sub` must both be rejected.
    fs_err::remove_dir_all(repo.join("pkg"))?;
    std::os::unix::fs::symlink(outside.path(), repo.join("pkg"))?;

    let cwd = repo.to_str().context("repo")?.to_owned();
    assert_eq!(list_workspace_files(cwd).await?, [".gitmodules", "root.rs"]);
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_scan_enforces_streaming_entry_and_byte_budgets() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    for i in 0..10 {
        fs_err::write(repo.join(format!("file_{i:02}.rs")), "")?;
    }
    run_git_test(&repo, &["add", "."])?;
    run_git_test(&repo, &["commit", "-m", "seed"])?;

    assert!(git_scan_with_budget_for_test(&repo, 1, 4096).await.is_err());
    assert!(git_scan_with_budget_for_test(&repo, 100, 10).await.is_err());
    assert_eq!(
        git_scan_with_budget_for_test(&repo, 100, 4096).await?.len(),
        10
    );
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_honors_dot_ignore_rules() -> Result<()> {
    // 1. Root `.ignore` excludes tracked files (e.g. `vendor/Target.ts`) so `src/Target.ts`
    //    resolves uniquely instead of becoming ambiguous.
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(repo.join("src"))?;
    fs_err::create_dir_all(repo.join("vendor"))?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    fs_err::write(repo.join(".ignore"), "vendor/\n")?;
    fs_err::write(repo.join("src/Target.ts"), "")?;
    fs_err::write(repo.join("vendor/Target.ts"), "")?;
    run_git_test(&repo, &["add", "."])?;
    run_git_test(&repo, &["commit", "-m", "seed"])?;

    let cwd = repo.to_str().context("repo")?.to_owned();
    assert_eq!(
        list_workspace_files(cwd.clone()).await?,
        [".ignore", "src/Target.ts"]
    );
    let resolved = resolve_workspace_basenames(cwd, vec!["Target.ts".into()]).await?;
    assert_eq!(
        resolved.get("Target.ts"),
        Some(&Some("src/Target.ts".to_owned()))
    );

    // 2. Nested `.ignore` inside a subdirectory also excludes matching tracked files.
    let nested_repo = root.path().join("nested_ignore");
    fs_err::create_dir_all(nested_repo.join("pkg/gen"))?;
    fs_err::create_dir_all(nested_repo.join("pkg/src"))?;
    run_git_test(&nested_repo, &["init", "-b", "main"])?;
    fs_err::write(nested_repo.join("pkg/.ignore"), "gen/\n")?;
    fs_err::write(nested_repo.join("pkg/gen/Widget.ts"), "")?;
    fs_err::write(nested_repo.join("pkg/src/Widget.ts"), "")?;
    run_git_test(&nested_repo, &["add", "."])?;
    run_git_test(&nested_repo, &["commit", "-m", "seed"])?;

    let nested_cwd = nested_repo.to_str().context("nested")?.to_owned();
    assert_eq!(
        list_workspace_files(nested_cwd.clone()).await?,
        ["pkg/.ignore", "pkg/src/Widget.ts"]
    );
    let nested_resolved = resolve_workspace_basenames(nested_cwd, vec!["Widget.ts".into()]).await?;
    assert_eq!(
        nested_resolved.get("Widget.ts"),
        Some(&Some("pkg/src/Widget.ts".to_owned()))
    );

    // 3. Gitignored nested `.ignore` (not returned by `git ls-files`) must still apply its rules.
    let gitignored_dot_ignore = root.path().join("gitignored_dot_ignore");
    fs_err::create_dir_all(gitignored_dot_ignore.join("pkg/gen"))?;
    fs_err::create_dir_all(gitignored_dot_ignore.join("pkg/src"))?;
    run_git_test(&gitignored_dot_ignore, &["init", "-b", "main"])?;
    fs_err::write(gitignored_dot_ignore.join(".gitignore"), ".ignore\n")?;
    fs_err::write(gitignored_dot_ignore.join("pkg/gen/Widget.ts"), "")?;
    fs_err::write(gitignored_dot_ignore.join("pkg/src/Widget.ts"), "")?;
    run_git_test(&gitignored_dot_ignore, &["add", "."])?;
    run_git_test(&gitignored_dot_ignore, &["commit", "-m", "seed"])?;
    // Untracked AND gitignored `pkg/.ignore` excludes `gen/`.
    fs_err::write(gitignored_dot_ignore.join("pkg/.ignore"), "gen/\n")?;

    let gi_cwd = gitignored_dot_ignore.to_str().context("gi")?.to_owned();
    assert_eq!(
        list_workspace_files(gi_cwd.clone()).await?,
        [".gitignore", "pkg/src/Widget.ts"]
    );
    let gi_resolved = resolve_workspace_basenames(gi_cwd, vec!["Widget.ts".into()]).await?;
    assert_eq!(
        gi_resolved.get("Widget.ts"),
        Some(&Some("pkg/src/Widget.ts".to_owned()))
    );

    // 4. Gitignored nested `.ignore` that un-ignores an untracked file under a directory with
    //    no other Git candidates must still trigger the `.ignore` fallback.
    let unignore_repo = root.path().join("gitignored_unignore");
    fs_err::create_dir_all(unignore_repo.join("pkg"))?;
    run_git_test(&unignore_repo, &["init", "-b", "main"])?;
    fs_err::write(unignore_repo.join(".gitignore"), ".ignore\n*.ts\n")?;
    run_git_test(&unignore_repo, &["add", ".gitignore"])?;
    run_git_test(&unignore_repo, &["commit", "-m", "seed"])?;
    fs_err::write(unignore_repo.join("pkg/.ignore"), "!Widget.ts\n")?;
    fs_err::write(unignore_repo.join("pkg/Widget.ts"), "")?;

    let un_cwd = unignore_repo.to_str().context("unignore")?.to_owned();
    assert_eq!(
        list_workspace_files(un_cwd.clone()).await?,
        [".gitignore", "pkg/Widget.ts"]
    );
    let un_resolved = resolve_workspace_basenames(un_cwd, vec!["Widget.ts".into()]).await?;
    assert_eq!(
        un_resolved.get("Widget.ts"),
        Some(&Some("pkg/Widget.ts".to_owned()))
    );

    // 5. A large subtree excluded by a nested `.ignore` can overflow Git's streaming budget
    //    before nested rules are inspected, yet the bounded walk fallback succeeds when the
    //    visible listing fits within budget.
    let budget_repo = root.path().join("nested_ignore_budget");
    fs_err::create_dir_all(budget_repo.join("pkg/huge"))?;
    run_git_test(&budget_repo, &["init", "-b", "main"])?;
    fs_err::write(budget_repo.join("keep.rs"), "")?;
    fs_err::write(budget_repo.join("pkg/.ignore"), "huge/\n")?;
    for i in 0..20 {
        fs_err::write(budget_repo.join(format!("pkg/huge/gen_{i:02}.rs")), "")?;
    }
    run_git_test(&budget_repo, &["add", "."])?;
    run_git_test(&budget_repo, &["commit", "-m", "seed"])?;
    // `git_scan` overflows at max_bytes=120 on the 20 tracked files under `pkg/huge/`,
    // while the visible listing (`keep.rs`, `pkg/.ignore`) is only 18 bytes.
    assert!(
        git_scan_with_budget_for_test(&budget_repo, 100, 120)
            .await
            .is_err()
    );
    let budget_cwd = budget_repo.to_str().context("budget")?.to_owned();
    assert_eq!(
        list_workspace_files_with_budget_for_test(budget_cwd, 100, 120).await?,
        ["keep.rs", "pkg/.ignore"]
    );
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_does_not_inherit_gitignore_above_repository_root() -> Result<()> {
    let root = tempfile::tempdir()?;
    // Parent directory outside the child repository ignores `*.rs`.
    fs_err::write(root.path().join(".gitignore"), "*.rs\n")?;
    let child = root.path().join("child_repo");
    fs_err::create_dir_all(&child)?;
    run_git_test(&child, &["init", "-b", "main"])?;
    fs_err::write(child.join("main.rs"), "fn main() {}")?;
    run_git_test(&child, &["add", "main.rs"])?;
    run_git_test(&child, &["commit", "-m", "seed"])?;

    let cwd = child.to_str().context("child")?.to_owned();
    assert_eq!(list_workspace_files(cwd).await?, ["main.rs"]);
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_filters_tracked_files_excluded_by_gitignore() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(repo.join("docs"))?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    fs_err::write(repo.join("README.md"), "# root")?;
    fs_err::write(repo.join("docs/README.md"), "# docs")?;
    run_git_test(&repo, &["add", "."])?;
    run_git_test(&repo, &["commit", "-m", "seed"])?;
    // Add `.gitignore` excluding tracked root `/README.md` without removing it from index.
    fs_err::write(repo.join(".gitignore"), "/README.md\n")?;

    let cwd = repo.to_str().context("repo")?.to_owned();
    assert_eq!(
        list_workspace_files(cwd.clone()).await?,
        [".gitignore", "docs/README.md"]
    );
    let resolved = resolve_workspace_basenames(cwd, vec!["README.md".into()]).await?;
    assert_eq!(
        resolved.get("README.md"),
        Some(&Some("docs/README.md".to_owned()))
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_files_git_preserves_unix_backslashes_and_rejects_escaping_paths() -> Result<()> {
    for escaping in ["../outside", "a/../b", "/etc/passwd", "./a", "a//b", ""] {
        assert!(
            !is_safe_workspace_rel_path_for_test(escaping),
            "must reject {escaping:?}"
        );
    }
    assert!(is_safe_workspace_rel_path_for_test(r"..\outside"));

    let root = tempfile::tempdir()?;
    let outside = root.path().join("outside");
    fs_err::create_dir_all(&outside)?;
    run_git_test(&outside, &["init", "-b", "main"])?;
    fs_err::write(outside.join("secret.rs"), "secret")?;
    run_git_test(&outside, &["add", "secret.rs"])?;
    run_git_test(&outside, &["commit", "-m", "outside"])?;

    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    // On Unix, `..\outside` is a literal filename inside `repo`, never a parent traversal
    // into the sibling `../outside` repository.
    fs_err::write(repo.join(r"..\outside"), "literal file")?;
    fs_err::write(repo.join("root.rs"), "")?;
    run_git_test(&repo, &["add", "."])?;
    run_git_test(&repo, &["commit", "-m", "seed"])?;

    let cwd = repo.to_str().context("repo")?.to_owned();
    assert_eq!(list_workspace_files(cwd).await?, [r"..\outside", "root.rs"]);
    Ok(())
}

#[tokio::test]
async fn workspace_files_git_enforces_cumulative_byte_budget_across_nested_repos() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    run_git_test(&repo, &["init", "-b", "main"])?;
    fs_err::write(repo.join("root.rs"), "")?;
    run_git_test(&repo, &["add", "root.rs"])?;
    run_git_test(&repo, &["commit", "-m", "root"])?;

    // Two nested repositories whose prefixed paths each fit under 80 bytes on their own,
    // but whose combined prefixed output (`nested_a/alpha_file.rs` + `nested_a/beta_file.rs`
    // + `nested_b/gamma_file.rs` + `nested_b/delta_file.rs` + `root.rs` = 95 bytes) exceeds 80.
    for (dir, files) in [
        ("nested_a", ["alpha_file.rs", "beta_file.rs"]),
        ("nested_b", ["gamma_file.rs", "delta_file.rs"]),
    ] {
        let sub = repo.join(dir);
        fs_err::create_dir_all(&sub)?;
        run_git_test(&sub, &["init", "-b", "main"])?;
        for f in files {
            fs_err::write(sub.join(f), "")?;
        }
        run_git_test(&sub, &["add", "."])?;
        run_git_test(&sub, &["commit", "-m", "sub"])?;
    }

    assert!(git_scan_with_budget_for_test(&repo, 100, 80).await.is_err());
    assert_eq!(
        git_scan_with_budget_for_test(&repo, 100, 200).await?,
        [
            "nested_a/alpha_file.rs",
            "nested_a/beta_file.rs",
            "nested_b/delta_file.rs",
            "nested_b/gamma_file.rs",
            "root.rs",
        ]
    );
    Ok(())
}

#[test]
fn stale_saves_return_disk_content_and_require_its_hash() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let path = root.path().join("document.md");
    fs_err::write(&path, "initial")?;
    let files = Files::default();
    let original = files.read("document.md", cwd)?;
    assert!(std::path::Path::new(&original.path).is_absolute());
    fs_err::write(&path, "external")?;
    let conflict = files.write("document.md", cwd, "local".into(), &original.hash)?;
    let Save::Conflict { document } = conflict else {
        panic!("stale save succeeded")
    };
    assert_eq!(document.content, "external");
    assert_eq!(
        serde_json::to_value(files.write("document.md", cwd, "local".into(), &original.hash)?)?["status"],
        "conflict"
    );
    assert_eq!(fs_err::read_to_string(&path)?, "external");
    fs_err::write(&path, "another external edit")?;
    assert!(matches!(
        files.write("document.md", cwd, "local".into(), &document.hash)?,
        Save::Conflict { .. }
    ));
    let latest = files.read("document.md", cwd)?;
    let saved = files.write("document.md", cwd, "local".into(), &latest.hash)?;
    let Save::Saved { document } = saved else {
        panic!("reviewed save conflicted")
    };
    assert_eq!(document.content, "local");
    assert_eq!(files.read("document.md", cwd)?.hash, document.hash);
    assert_eq!(fs_err::read_dir(root.path())?.count(), 1);
    Ok(())
}

#[test]
fn simultaneous_app_saves_cannot_both_use_the_same_hash() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    fs_err::write(root.path().join("document.md"), "initial")?;
    let files = Arc::new(Files::default());
    let hash = files.read("document.md", cwd)?.hash;
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for index in 0..2 {
        let files = files.clone();
        let barrier = barrier.clone();
        let hash = hash.clone();
        let cwd = cwd.to_owned();
        workers.push(
            std::thread::Builder::new()
                .name(format!("document-save-{index}"))
                .spawn(move || {
                    barrier.wait();
                    files.write("document.md", &cwd, format!("edit {index}"), &hash)
                })?,
        );
    }
    barrier.wait();
    let outcomes = workers
        .into_iter()
        .map(|worker| worker.join().expect("save thread panicked"))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(
        outcomes
            .iter()
            .filter(|save| matches!(save, Save::Saved { .. }))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|save| matches!(save, Save::Conflict { .. }))
            .count(),
        1
    );
    Ok(())
}

#[test]
fn document_limits_reject_invalid_utf8_and_never_truncate() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let path = root.path().join("document.md");
    let files = Files::default();
    fs_err::write(&path, [0xff, 0xfe])?;
    assert!(format!("{:#}", files.read("document.md", cwd).unwrap_err()).contains("UTF-8"));
    fs_err::write(&path, "a".repeat(2 * 1024 * 1024 + 1))?;
    assert!(
        files
            .read("document.md", cwd)
            .unwrap_err()
            .to_string()
            .contains("2 MiB")
    );
    fs_err::write(&path, "a".repeat(2 * 1024 * 1024))?;
    let original = files.read("document.md", cwd)?;
    assert!(
        files
            .write(
                "document.md",
                cwd,
                "b".repeat(2 * 1024 * 1024 + 1),
                &original.hash
            )
            .is_err()
    );
    assert_eq!(files.read("document.md", cwd)?.hash, original.hash);
    fs_err::remove_file(&path)?;
    assert!(
        files
            .write("document.md", cwd, "local".into(), &original.hash)
            .is_err()
    );
    assert!(!path.exists());
    assert!(files.read(".", cwd).is_err());
    Ok(())
}

#[test]
fn document_rename_preserves_content_hash_and_directory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    fs_err::create_dir(root.path().join("nested"))?;
    fs_err::write(
        root.path().join("nested/document.md"),
        "# 日本語\n\r\ncontent\n",
    )?;
    let files = Files::default();
    let original = files.read("nested/document.md", cwd)?;
    let renamed = files.rename("nested/document.md", cwd, "新しい plan.md")?;
    let destination = fs_err::canonicalize(root.path().join("nested/新しい plan.md"))?;
    assert_eq!(renamed.path, destination.to_str().context("renamed path")?);
    assert_eq!(renamed.content, original.content);
    assert_eq!(renamed.hash, original.hash);
    assert!(!root.path().join("nested/document.md").exists());
    assert_eq!(fs_err::read_to_string(&destination)?, original.content);
    assert_eq!(
        fs_err::read_dir(destination.parent().context("parent")?)?.count(),
        1
    );
    assert_eq!(
        serde_json::to_value(&renamed)?,
        json!({"path": renamed.path, "content": original.content, "hash": original.hash})
    );
    let renamed_again = files.rename(&renamed.path, cwd, ".hidden.md")?;
    assert_eq!(renamed_again.hash, original.hash);
    assert!(!destination.exists());
    Ok(())
}

#[test]
fn document_rename_rejects_invalid_names_without_changing_source() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    fs_err::write(root.path().join("document.md"), "original")?;
    let files = Files::default();
    for name in [
        "",
        " ",
        "\t\n",
        ".",
        "..",
        "../escape",
        "nested/name",
        "/absolute",
        "nested\\name",
        "nul\0name",
    ] {
        assert!(files.rename("document.md", cwd, name).is_err(), "{name:?}");
        assert_eq!(
            fs_err::read_to_string(root.path().join("document.md"))?,
            "original"
        );
        assert_eq!(fs_err::read_dir(root.path())?.count(), 1);
    }
    Ok(())
}

#[test]
fn document_rename_never_replaces_existing_destinations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    fs_err::write(root.path().join("document.md"), "original")?;
    fs_err::write(root.path().join("existing.md"), "existing")?;
    fs_err::create_dir(root.path().join("directory"))?;
    fs_err::hard_link(
        root.path().join("document.md"),
        root.path().join("alias.md"),
    )?;
    let files = Files::default();
    for name in ["existing.md", "directory", "document.md", "alias.md"] {
        assert!(files.rename("document.md", cwd, name).is_err(), "{name}");
        assert_eq!(
            fs_err::read_to_string(root.path().join("document.md"))?,
            "original"
        );
        assert_eq!(
            fs_err::read_to_string(root.path().join("existing.md"))?,
            "existing"
        );
        assert!(root.path().join("directory").is_dir());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn document_rename_rejects_dangling_destination_symlinks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    fs_err::write(root.path().join("document.md"), "original")?;
    let destination = root.path().join("dangling.md");
    std::os::unix::fs::symlink("missing.md", &destination)?;
    assert!(
        Files::default()
            .rename("document.md", cwd, "dangling.md")
            .is_err()
    );
    assert_eq!(
        fs_err::read_link(destination)?,
        std::path::Path::new("missing.md")
    );
    assert_eq!(
        fs_err::read_to_string(root.path().join("document.md"))?,
        "original"
    );
    Ok(())
}

#[test]
fn document_rename_rejects_missing_readonly_and_unsupported_sources() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let path = root.path().join("document.md");
    let files = Files::default();
    assert!(files.rename("document.md", cwd, "renamed.md").is_err());
    assert!(files.rename(".", cwd, "renamed.md").is_err());
    for content in [vec![0xff], vec![b'a'; 2 * 1024 * 1024 + 1]] {
        fs_err::write(&path, &content)?;
        assert!(files.rename("document.md", cwd, "renamed.md").is_err());
        assert_eq!(fs_err::read(&path)?, content);
        assert!(!root.path().join("renamed.md").exists());
    }
    fs_err::write(&path, "readonly")?;
    let original_permissions = fs_err::metadata(&path)?.permissions();
    let mut permissions = original_permissions.clone();
    permissions.set_readonly(true);
    fs_err::set_permissions(&path, permissions)?;
    let result = files.rename("document.md", cwd, "renamed.md");
    fs_err::set_permissions(&path, original_permissions)?;
    assert!(result.unwrap_err().to_string().contains("read-only"));
    assert_eq!(fs_err::read_to_string(&path)?, "readonly");
    assert!(!root.path().join("renamed.md").exists());
    Ok(())
}

#[test]
fn simultaneous_document_renames_cannot_replace_each_other() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for index in 0..2 {
        let source = format!("document-{index}.md");
        fs_err::write(root.path().join(&source), &source)?;
        let barrier = barrier.clone();
        let cwd = cwd.to_owned();
        workers.push(
            std::thread::Builder::new()
                .name(format!("document-rename-{index}"))
                .spawn(move || {
                    barrier.wait();
                    Files::default().rename(&source, &cwd, "renamed.md")
                })?,
        );
    }
    barrier.wait();
    let outcomes = workers
        .into_iter()
        .map(|worker| worker.join().expect("rename thread panicked"))
        .collect::<Vec<_>>();
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    let renamed = outcomes
        .into_iter()
        .find_map(Result::ok)
        .context("successful rename")?;
    assert_eq!(
        fs_err::read_to_string(root.path().join("renamed.md"))?,
        renamed.content
    );
    assert!(!root.path().join(&renamed.content).exists());
    assert_eq!(fs_err::read_dir(root.path())?.count(), 2);
    Ok(())
}

#[test]
fn document_rename_preserves_racing_external_replacements() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let files = Files::default();
    for index in 0..128 {
        let source = root.path().join(format!("document-{index}.md"));
        let replacement = root.path().join(format!("replacement-{index}.md"));
        let name = format!("renamed-{index}.md");
        fs_err::write(&source, "original")?;
        fs_err::write(&replacement, "external replacement")?;
        let barrier = Arc::new(Barrier::new(2));
        let worker_barrier = barrier.clone();
        let worker_source = source.clone();
        let worker = std::thread::Builder::new()
            .name(format!("document-replacement-{index}"))
            .spawn(move || {
                worker_barrier.wait();
                fs_err::rename(replacement, worker_source)
            })?;
        barrier.wait();
        let result = files.rename(source.to_str().context("source path")?, cwd, &name);
        worker.join().expect("replacement thread panicked")?;
        let renamed = result?;
        let on_disk = files.read(&name, cwd)?;
        assert_eq!(renamed.content, on_disk.content);
        assert_eq!(renamed.hash, on_disk.hash);
        let replacement_preserved = match fs_err::read_to_string(&source) {
            Ok(content) => content == "external replacement",
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                on_disk.content == "external replacement"
            }
            Err(error) => return Err(error.into()),
        };
        assert!(
            replacement_preserved,
            "external replacement lost in attempt {index}"
        );
    }
    Ok(())
}

#[test]
fn document_watch_survives_replacement_deletion_and_recreation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let path = root.path().join("document.md");
    fs_err::write(&path, "initial")?;
    let files = Files::default();
    let (send, receive) = mpsc::channel();
    let initial = files.watch("document.md", cwd, "editor".into(), move |change| {
        let _ = send.send(change);
    })?;
    assert_eq!(initial.content, "initial");
    assert!(
        files
            .watch("document.md", cwd, "editor".into(), drop)
            .is_err()
    );
    let replacement = root.path().join("replacement");
    fs_err::write(&replacement, "replacement")?;
    fs_err::rename(&replacement, &path)?;
    let replaced = wait_for(&receive, |change| {
        change
            .document
            .as_ref()
            .is_some_and(|document| document.content == "replacement")
    })?;
    assert_eq!(replaced.token, "editor");
    assert!(replaced.error.is_none());
    fs_err::remove_file(&path)?;
    wait_for(&receive, |change| change.error.is_some())?;
    fs_err::write(&path, "recreated")?;
    wait_for(&receive, |change| {
        change
            .document
            .as_ref()
            .is_some_and(|document| document.content == "recreated")
    })?;
    files.unwatch("editor");
    files.unwatch("editor");
    files.watch("document.md", cwd, "editor".into(), drop)?;
    files.unwatch("editor");
    Ok(())
}

#[test]
fn failed_initial_watch_cleans_up_its_token() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("temporary path")?;
    let path = root.path().join("document.md");
    fs_err::write(&path, [0xff])?;
    let files = Files::default();
    assert!(
        files
            .watch("document.md", cwd, "editor".into(), drop)
            .is_err()
    );
    fs_err::write(&path, "valid")?;
    let document = files.watch("document.md", cwd, "editor".into(), drop)?;
    assert_eq!(serde_json::to_value(document)?["content"], json!("valid"));
    files.unwatch("editor");
    Ok(())
}

fn wait_for(receive: &mpsc::Receiver<Change>, matches: impl Fn(&Change) -> bool) -> Result<Change> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let change = receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .context("waiting for matching document change")?;
        if matches(&change) {
            return Ok(change);
        }
    }
}

/// A peer that fails every `path_hash` it is forwarded, as one whose answer
/// took longer than the link waits does, and records what it is sent.
struct Unanswering {
    sent: parking_lot::Mutex<Vec<crate::session::Request>>,
    canceled: tokio::sync::Notify,
}

impl crate::peers::Session for Unanswering {
    fn request(
        &self,
        request: crate::session::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>>
    {
        Box::pin(async move {
            let hash = matches!(request, crate::session::Request::PathHash { .. });
            let cancel = matches!(request, crate::session::Request::CancelPathHash { .. });
            self.sent.lock().push(request);
            if cancel {
                self.canceled.notify_one();
            }
            anyhow::ensure!(
                !hash,
                "{}peer did not answer within 30s",
                crate::link::LINK_ERROR
            );
            Ok(json!({"canceled": true}))
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> serde_json::Value {
        json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
    }
}

/// A hash forwarded to another host whose call fails (its deadline, a
/// dropped link) is canceled there, under the name the window gave it, so
/// the peer does not read on for a caller that has given up.
#[tokio::test(flavor = "multi_thread")]
async fn a_forwarded_hash_whose_call_fails_is_canceled_on_its_host() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let peer = Arc::new(Unanswering {
        sent: parking_lot::Mutex::new(Vec::new()),
        canceled: tokio::sync::Notify::new(),
    });
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "peer-host".into(),
        "peer".into(),
        peer.clone(),
    )))?;
    let canceled = peer.canceled.notified();
    let failed = crate::session::handle_in(
        &core,
        crate::action::Actor::User,
        crate::session::Request::PathHash {
            path: "/data/large.bin".into(),
            cwd: "/data".into(),
            host: Some("peer-host".into()),
            call: Some("call-9".into()),
        },
        None,
    )
    .await;
    assert!(failed.is_err());
    tokio::time::timeout(Duration::from_secs(30), canceled)
        .await
        .context("the peer was never told to cancel")?;
    let sent = peer.sent.lock();
    assert!(
        matches!(
            sent.as_slice(),
            [
                crate::session::Request::PathHash { call: Some(hashed), host: None, .. },
                crate::session::Request::CancelPathHash { call: canceled, host: None },
            ] if hashed == "call-9" && canceled == "call-9"
        ),
        "{:?}",
        sent.iter()
            .map(crate::session::Request::name)
            .collect::<Vec<_>>()
    );
    Ok(())
}

/// A peer that answers a forwarded `path_hash` only when the test lets it.
struct Slow {
    answer: tokio::sync::Semaphore,
}

impl crate::peers::Session for Slow {
    fn request(
        &self,
        _request: crate::session::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>>
    {
        Box::pin(async move {
            let _answer = self.answer.acquire().await?;
            Ok(json!({"hash": "abc"}))
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> serde_json::Value {
        json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
    }
}

/// A path hash has no peer deadline: one a peer takes longer over than
/// any other call may (a large file on a slow disk) still arrives, where
/// every other call keeps its deadline.
#[tokio::test(start_paused = true)]
async fn a_forwarded_path_hash_arrives_however_long_it_takes() -> Result<()> {
    let hash = crate::session::Request::PathHash {
        path: "/data/large.bin".into(),
        cwd: "/data".into(),
        host: None,
        call: Some("call-1".into()),
    };
    assert_eq!(hash.peer_timeout(), None);
    let ping = crate::session::Request::Ping {
        sent_at: "now".into(),
    };
    assert_eq!(ping.peer_timeout(), Some(Duration::from_secs(30)));
    let slow = Arc::new(Slow {
        answer: tokio::sync::Semaphore::new(0),
    });
    let peer = Arc::new(crate::peers::Peer::new(
        "peer-host".into(),
        "peer".into(),
        slow.clone(),
    ));
    let call = tokio::spawn({
        let peer = peer.clone();
        async move { peer.call(hash).await }
    });
    tokio::time::advance(Duration::from_secs(10 * 60)).await;
    assert!(!call.is_finished(), "still waiting, ten minutes on");
    slow.answer.add_permits(1);
    assert_eq!(call.await??, json!({"hash": "abc"}));
    Ok(())
}

/// A peer that holds every forwarded `path_hash` open, as one reading a
/// large file does, and records what it is sent.
struct Reading {
    sent: parking_lot::Mutex<Vec<crate::session::Request>>,
    hashing: tokio::sync::Notify,
    canceled: tokio::sync::Notify,
}

impl crate::peers::Session for Reading {
    fn request(
        &self,
        request: crate::session::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>>
    {
        Box::pin(async move {
            let hash = matches!(request, crate::session::Request::PathHash { .. });
            self.sent.lock().push(request);
            if hash {
                self.hashing.notify_one();
                std::future::pending::<()>().await;
            }
            self.canceled.notify_one();
            Ok(json!({"canceled": true}))
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> serde_json::Value {
        json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
    }
}

/// The reviewer's case: the window that asked goes away (its call on the
/// hub is dropped) while the hub and the peer stay linked. The hub cancels
/// the hash on the peer, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_forwarded_hash_whose_caller_goes_is_canceled_on_its_host() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let peer = Arc::new(Reading {
        sent: parking_lot::Mutex::new(Vec::new()),
        hashing: tokio::sync::Notify::new(),
        canceled: tokio::sync::Notify::new(),
    });
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "peer-host".into(),
        "peer".into(),
        peer.clone(),
    )))?;
    let (hashing, canceled) = (peer.hashing.notified(), peer.canceled.notified());
    let call = tokio::spawn({
        let core = core.clone();
        async move {
            crate::session::handle_in(
                &core,
                crate::action::Actor::User,
                crate::session::Request::PathHash {
                    path: "/data/large.bin".into(),
                    cwd: "/data".into(),
                    host: Some("peer-host".into()),
                    call: Some("call-7".into()),
                },
                None,
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), hashing)
        .await
        .context("the hash never reached the peer")?;
    call.abort();
    tokio::time::timeout(Duration::from_secs(30), canceled)
        .await
        .context("the peer was never told to cancel")?;
    let sent = peer.sent.lock();
    let cancels = sent
        .iter()
        .filter(|request| {
            matches!(request, crate::session::Request::CancelPathHash { call, host: None } if call == "call-7")
        })
        .count();
    assert_eq!(cancels, 1, "canceled once");
    Ok(())
}

/// A peer that answers every forwarded `path_hash` at once, and records
/// what it is sent.
struct Answering {
    sent: parking_lot::Mutex<Vec<crate::session::Request>>,
}

impl crate::peers::Session for Answering {
    fn request(
        &self,
        request: crate::session::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>>
    {
        Box::pin(async move {
            self.sent.lock().push(request);
            Ok(json!({"hash": "abc"}))
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> serde_json::Value {
        json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
    }
}

/// A forwarded hash that is answered cancels nothing, and its guard frees
/// what it held: the hub's state is referenced as often after a hundred
/// answered hashes as before them.
#[tokio::test(flavor = "multi_thread")]
async fn an_answered_forwarded_hash_cancels_nothing_and_keeps_nothing() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let peer = Arc::new(Answering {
        sent: parking_lot::Mutex::new(Vec::new()),
    });
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "peer-host".into(),
        "peer".into(),
        peer.clone(),
    )))?;
    let baseline = Arc::strong_count(&core.state);
    for call in 0..100 {
        let answer = crate::session::handle_in(
            &core,
            crate::action::Actor::User,
            crate::session::Request::PathHash {
                path: "/data/large.bin".into(),
                cwd: "/data".into(),
                host: Some("peer-host".into()),
                call: Some(format!("call-{call}")),
            },
            None,
        )
        .await?;
        assert_eq!(answer, json!({"hash": "abc"}));
    }
    assert_eq!(
        Arc::strong_count(&core.state),
        baseline,
        "no guard kept the hub"
    );
    let sent = peer.sent.lock();
    assert_eq!(sent.len(), 100);
    assert!(
        sent.iter()
            .all(|request| matches!(request, crate::session::Request::PathHash { .. })),
        "nothing was canceled"
    );
    Ok(())
}

/// A window's cancel of a hash its daemon forwarded is answered by that
/// daemon: the forward's wait ends, the hash answers none, and the daemon
/// cancels it on its host behind the hash on the same connection, once,
/// keeping nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_at_the_hub_follows_its_forwarded_hash_to_the_host() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let peer = Arc::new(Reading {
        sent: parking_lot::Mutex::new(Vec::new()),
        hashing: tokio::sync::Notify::new(),
        canceled: tokio::sync::Notify::new(),
    });
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "peer-host".into(),
        "peer".into(),
        peer.clone(),
    )))?;
    let window = Arc::new(crate::session::Watches::default());
    let hash = crate::session::Request::PathHash {
        path: "/data/large.bin".into(),
        cwd: "/data".into(),
        host: Some("peer-host".into()),
        call: Some("call-11".into()),
    };
    let (hashing, canceled) = (peer.hashing.notified(), peer.canceled.notified());
    // Registered as its line is read, as the data connection does.
    let registered = crate::files::register_hash(window.id(), &hash);
    let call = tokio::spawn({
        let (core, window) = (core.clone(), window.clone());
        async move {
            crate::session::handle_in(&core, crate::action::Actor::User, hash, Some(&window)).await
        }
    });
    tokio::time::timeout(Duration::from_secs(30), hashing)
        .await
        .context("the hash never reached its host")?;
    let cancel = crate::session::Request::CancelPathHash {
        call: "call-11".into(),
        host: Some("peer-host".into()),
    };
    assert_eq!(
        crate::session::handle_in(&core, crate::action::Actor::User, cancel, Some(&window)).await?,
        json!({"canceled": true})
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(30), call).await???,
        json!({"hash": null})
    );
    tokio::time::timeout(Duration::from_secs(30), canceled)
        .await
        .context("the host was never told to cancel")?;
    let sent: Vec<&str> = peer
        .sent
        .lock()
        .iter()
        .map(crate::session::Request::name)
        .collect();
    assert_eq!(sent, ["path_hash", "cancel_path_hash"], "in order, once");
    drop(registered);
    assert_eq!(crate::files::hashes_of(window.id()), 0, "nothing kept");
    Ok(())
}

fn minimal_top_band_pdf() -> Vec<u8> {
    let stream = b"0 0 0 rg\n0 594 612 198 re\nf\n";
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = Vec::new();
    let push_obj = |pdf: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
        offsets.push(pdf.len());
        let id = offsets.len();
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };
    push_obj(&mut pdf, &mut offsets, b"<< /Type /Catalog /Pages 2 0 R >>");
    push_obj(
        &mut pdf,
        &mut offsets,
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    );
    push_obj(
        &mut pdf,
        &mut offsets,
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>",
    );
    let mut content_obj = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
    content_obj.extend_from_slice(stream);
    content_obj.extend_from_slice(b"endstream");
    push_obj(&mut pdf, &mut offsets, &content_obj);

    let xref_offset = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
    );
    pdf
}

#[tokio::test]
async fn attachment_previews_extract_bounded_text_detect_binaries_and_support_etags() -> Result<()>
{
    let (_root, core) = crate::session_tests::core()?;
    let attachments_dir = core.state.root.join("attachments");
    fs_err::create_dir_all(&attachments_dir)?;

    // Multi-byte UTF-8 character ('🦀', 4 bytes) straddling byte 8192 is trimmed cleanly, not rejected as binary.
    let mut boundary = vec![b'a'; 8190];
    boundary.extend_from_slice("🦀\nafter".as_bytes());
    let md_path = attachments_dir.join("hello.md");
    fs_err::write(
        &md_path,
        "\n\n# Summary of Today\n\n\n## Details\n\t- Item one\n",
    )?;
    let boundary_path = attachments_dir.join("boundary.txt");
    fs_err::write(&boundary_path, &boundary)?;
    let bin_path = attachments_dir.join("archive.zip");
    fs_err::write(&bin_path, b"PK\x03\x04\x00\x00binary")?;

    let md_preview = crate::files::read_attachment_preview(
        md_path.to_str().context("md path")?.into(),
        String::new(),
    )
    .await?;
    assert_eq!(
        md_preview,
        crate::files::AttachmentPreview::Text {
            path: fs_err::canonicalize(&md_path)?
                .to_str()
                .context("canon md")?
                .into(),
            text: "# Summary of Today\n\n## Details\n\t- Item one".into(),
            size: Some(46),
        }
    );

    let tsv_path = attachments_dir.join("metrics.tsv");
    fs_err::write(&tsv_path, "Name\tValue\nalpha\t1\n")?;
    let tsv_preview = crate::files::read_attachment_preview(
        tsv_path.to_str().context("tsv path")?.into(),
        String::new(),
    )
    .await?;
    assert_eq!(
        tsv_preview,
        crate::files::AttachmentPreview::Text {
            path: fs_err::canonicalize(&tsv_path)?
                .to_str()
                .context("canon tsv")?
                .into(),
            text: "Name\tValue\nalpha\t1".into(),
            size: Some(19),
        }
    );

    let mut bom_boundary = vec![0xef, 0xbb, 0xbf];
    bom_boundary.extend(std::iter::repeat_n(b'x', 8186));
    bom_boundary.extend_from_slice("🦀\nafter".as_bytes());
    let bom_path = attachments_dir.join("bom-boundary.txt");
    fs_err::write(&bom_path, &bom_boundary)?;
    let bom_preview = crate::files::read_attachment_preview(
        bom_path.to_str().context("bom path")?.into(),
        String::new(),
    )
    .await?;
    assert!(
        matches!(bom_preview, crate::files::AttachmentPreview::Text { ref text, .. } if text.len() == 120),
        "{bom_preview:?}"
    );

    let boundary_preview = crate::files::read_attachment_preview(
        boundary_path.to_str().context("boundary path")?.into(),
        String::new(),
    )
    .await?;
    assert!(
        matches!(boundary_preview, crate::files::AttachmentPreview::Text { ref text, .. } if text.len() == 120),
        "{boundary_preview:?}"
    );

    let bin_preview = crate::files::read_attachment_preview(
        bin_path.to_str().context("bin path")?.into(),
        String::new(),
    )
    .await?;
    assert!(matches!(
        bin_preview,
        crate::files::AttachmentPreview::Binary { size: 12, .. }
    ));

    // Peer session confinement permits `<root>/attachments` and honors `known` etags,
    // while denying `<root>/threads.sqlite`.
    let peer_actor = crate::action::Actor::Peer("peer-1".into());
    let reply = crate::session::handle_in(
        &core,
        peer_actor.clone(),
        crate::session::Request::ReadAttachmentPreview {
            path: md_path.to_str().context("md path")?.into(),
            cwd: String::new(),
            host: None,
            known: None,
        },
        None,
    )
    .await?;
    assert_eq!(reply["kind"], "text");
    let etag = reply["etag"].as_str().context("etag")?.to_owned();
    let unchanged = crate::session::handle_in(
        &core,
        peer_actor.clone(),
        crate::session::Request::ReadAttachmentPreview {
            path: md_path.to_str().context("md path")?.into(),
            cwd: String::new(),
            host: None,
            known: Some(etag.clone()),
        },
        None,
    )
    .await?;
    assert_eq!(unchanged["unchanged"], true);
    assert_eq!(unchanged["etag"], etag);

    let denied = crate::session::handle_in(
        &core,
        peer_actor,
        crate::session::Request::ReadAttachmentPreview {
            path: core
                .state
                .root
                .join("threads.sqlite")
                .to_str()
                .context("db path")?
                .into(),
            cwd: String::new(),
            host: None,
            known: None,
        },
        None,
    )
    .await;
    assert!(denied.is_err(), "database file must stay denied to peers");

    // Replacing an intermediate workspace directory with a symlink between confinement
    // resolution and opening must be rejected rather than reading outside the workspace.
    #[cfg(unix)]
    {
        let ws_root = tempfile::tempdir()?;
        let outside_root = tempfile::tempdir()?;
        let sub_dir = ws_root.path().join("sub");
        fs_err::create_dir_all(&sub_dir)?;
        let ws_file = sub_dir.join("note.txt");
        fs_err::write(&ws_file, "workspace note\n")?;
        let resolved_ws_file = fs_err::canonicalize(&ws_file)?;

        let outside_secret = outside_root.path().join("note.txt");
        fs_err::write(&outside_secret, "ANCESTOR_SWAP_SECRET_MARKER\n")?;
        let moved_sub = ws_root.path().join("sub-orig");
        fs_err::rename(&sub_dir, &moved_sub)?;
        std::os::unix::fs::symlink(outside_root.path(), &sub_dir)?;

        let swap_err = crate::files::read_attachment_preview_resolved(resolved_ws_file)
            .await
            .unwrap_err();
        let swap_msg = format!("{swap_err:#}");
        assert!(
            !swap_msg.contains("ANCESTOR_SWAP_SECRET_MARKER"),
            "ancestor symlink swap error must not leak outside file contents: {swap_msg}"
        );
    }

    #[cfg(target_os = "macos")]
    {
        let pdf_path = attachments_dir.join("invoice.pdf");
        fs_err::write(&pdf_path, minimal_top_band_pdf())?;
        let pdf_preview = crate::files::read_attachment_preview(
            pdf_path.to_str().context("pdf path")?.into(),
            String::new(),
        )
        .await?;
        let crate::files::AttachmentPreview::Image { url, .. } = pdf_preview else {
            anyhow::bail!("expected rendered PDF image preview on macOS, got {pdf_preview:?}");
        };
        let encoded = url
            .strip_prefix("data:image/png;base64,")
            .context("PNG data URL")?;
        let decoded = image::load_from_memory(&STANDARD.decode(encoded)?)?.to_rgb8();
        assert_eq!(decoded.dimensions(), (320, 414));
        // Top band (drawn at PDF y = 594..792) must land at the top of the PNG, not upside-down.
        assert_eq!(decoded.get_pixel(160, 20).0, [0, 0, 0]);
        assert_eq!(decoded.get_pixel(160, 390).0, [255, 255, 255]);
    }

    Ok(())
}

#[tokio::test]
async fn pdf_preview_and_bounded_slices_handle_large_pdfs_and_confinement() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let ws = tempfile::tempdir()?;
    let cwd = ws.path().to_str().context("workspace path")?;
    let files = Files::default();

    // Small PDF (< 2 MiB) classifies as Preview::Pdf and is refused by read().
    let small_bytes = minimal_top_band_pdf();
    let small_path = ws.path().join("small.pdf");
    fs_err::write(&small_path, &small_bytes)?;
    assert!(matches!(
        files.preview("small.pdf", cwd)?,
        Preview::Pdf { .. }
    ));
    let read_err = files.read("small.pdf", cwd).unwrap_err();
    assert!(
        format!("{read_err:#}").contains("PDF"),
        "expected PDF refusal from read(), got: {read_err:#}"
    );

    // PDF larger than the 2 MiB editor limit (e.g. 3 MiB) still classifies as Preview::Pdf.
    let mut three_mib = small_bytes.clone();
    three_mib.resize(3 * 1024 * 1024, b' ');
    let large_path = ws.path().join("design-system.pdf");
    fs_err::write(&large_path, &three_mib)?;
    assert!(matches!(
        files.preview("design-system.pdf", cwd)?,
        Preview::Pdf { .. }
    ));

    // PDF exceeding the 64 MiB PDF limit falls back to Preview::TooLarge and read_pdf_slice rejects it.
    let huge_path = ws.path().join("huge.pdf");
    {
        let mut f = fs_err::File::create(&huge_path)?;
        std::io::Write::write_all(&mut f, b"%PDF-1.7\n")?;
        f.set_len(crate::files::MAX_PDF_BYTES as u64 + 1)?;
    }
    assert!(matches!(
        files.preview("huge.pdf", cwd)?,
        Preview::TooLarge { .. }
    ));
    assert!(
        crate::files::read_pdf_slice("huge.pdf".into(), cwd.into(), 0, 1024)
            .await
            .is_err()
    );

    // Non-PDF file named .pdf is refused by read_pdf_slice.
    let fake_path = ws.path().join("fake.pdf");
    fs_err::write(&fake_path, b"not a pdf at all")?;
    assert!(
        crate::files::read_pdf_slice("fake.pdf".into(), cwd.into(), 0, 1024)
            .await
            .is_err()
    );

    // Multi-slice read reassembles exact PDF bytes with a consistent revision.
    let first = crate::files::read_pdf_slice("small.pdf".into(), cwd.into(), 0, 128).await?;
    assert_eq!(first.total_bytes, small_bytes.len() as u64);
    assert_eq!(first.offset, 0);
    assert!(!first.eof);
    assert!(!first.revision.is_empty());
    let mut assembled = STANDARD.decode(&first.bytes_base64)?;
    let second =
        crate::files::read_pdf_slice("small.pdf".into(), cwd.into(), assembled.len() as u64, 4096)
            .await?;
    assert!(second.eof);
    assert_eq!(second.revision, first.revision);
    assembled.extend_from_slice(&STANDARD.decode(&second.bytes_base64)?);
    assert_eq!(assembled, small_bytes);

    // Session handling: capability gate, .git exclusion, and peer confinement.
    let req = crate::session::Request::ReadPdfSlice {
        path: "small.pdf".into(),
        cwd: cwd.into(),
        offset: 0,
        length: 128,
        host: None,
    };
    assert_eq!(req.requires(), Some(crate::link::PDF_SLICE));

    let git_dir = ws.path().join(".git");
    fs_err::create_dir_all(&git_dir)?;
    let git_pdf = git_dir.join("secret.pdf");
    fs_err::write(&git_pdf, &small_bytes)?;
    let git_err = crate::session::handle(
        &core,
        crate::action::Actor::User,
        crate::session::Request::ReadPdfSlice {
            path: ".git/secret.pdf".into(),
            cwd: cwd.into(),
            offset: 0,
            length: 128,
            host: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{git_err:#}").contains("Git metadata"),
        "expected .git refusal, got: {git_err:#}"
    );

    let attachments_dir = core.state.root.join("attachments");
    fs_err::create_dir_all(&attachments_dir)?;
    let att_pdf = attachments_dir.join("attached.pdf");
    fs_err::write(&att_pdf, &small_bytes)?;
    let peer = crate::action::Actor::Peer("remote-peer".into());
    let peer_att = crate::session::handle(
        &core,
        peer.clone(),
        crate::session::Request::ReadPdfSlice {
            path: att_pdf.to_str().context("att path")?.into(),
            cwd: String::new(),
            offset: 0,
            length: 4096,
            host: None,
        },
    )
    .await?;
    assert_eq!(peer_att["totalBytes"], small_bytes.len() as u64);
    assert_eq!(peer_att["eof"], true);

    // Peer cannot read a PDF outside owned workspaces or attachments/.
    let outside = tempfile::tempdir()?;
    let outside_pdf = outside.path().join("private.pdf");
    fs_err::write(&outside_pdf, &small_bytes)?;
    assert!(
        crate::session::handle(
            &core,
            peer,
            crate::session::Request::ReadPdfSlice {
                path: outside_pdf.to_str().context("outside path")?.into(),
                cwd: String::new(),
                offset: 0,
                length: 4096,
                host: None,
            },
        )
        .await
        .is_err()
    );

    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn local_image_fifo_is_rejected_without_stranding_a_blocking_worker() -> Result<()> {
    use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
    let root = tempfile::tempdir()?;
    let fifo = root.path().join("image.png");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes())?;
    // SAFETY: c_path is a valid NUL-terminated path in the temporary directory.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        read_image(
            fifo.to_string_lossy().into_owned(),
            root.path().to_string_lossy().into_owned(),
        ),
    )
    .await;
    if result.is_err() {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo);
    }
    assert!(
        result.is_ok(),
        "opening a FIFO must not block waiting for a writer"
    );
    assert!(result?.is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn confined_save_and_rename_work_below_search_only_ancestors() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let search = root.path().join("search-only");
    let workspace = search.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let path = workspace.join("document.md");
    let destination = workspace.join("renamed.md");
    std::fs::write(&path, "original")?;
    let path = std::fs::canonicalize(path)?;
    let destination = path.with_file_name(destination.file_name().unwrap());
    std::fs::set_permissions(&search, std::fs::Permissions::from_mode(0o111))?;
    let result = (|| -> Result<_> {
        let files = Files::default();
        let current = files.read_resolved(&path)?;
        let saved = files.write_resolved(&path, "changed".to_owned(), &current.hash)?;
        let renamed = files.rename_resolved(&path, &destination)?;
        Ok((saved, renamed))
    })();
    std::fs::set_permissions(&search, std::fs::Permissions::from_mode(0o700))?;
    let (saved, renamed) = result?;
    assert!(matches!(saved, Save::Saved { .. }));
    assert_eq!(renamed.path, destination.to_string_lossy());
    assert_eq!(std::fs::read_to_string(&destination)?, "changed");
    assert!(!path.exists());
    Ok(())
}
