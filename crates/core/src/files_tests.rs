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
    Change, Files, PathKind, Preview, Save, classify_path, list_workspace_files, open_image,
    path_hash, read_image,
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
