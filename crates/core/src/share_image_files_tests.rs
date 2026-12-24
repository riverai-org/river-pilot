//! Which pictures may leave this computer, with a real folder tree, and what
//! a share uploads once the user has picked.

use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use parking_lot::Mutex;
use river_pilot_harness::tools::BoxFuture;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    artifact_shares::{
        ShareAudienceKind, ShareCapabilities, ShareProvider, ShareProviderStatus,
        ShareRemoteResult, ShareRevoke, ShareUpload,
    },
    config::Config,
    model::Workspace,
    session::{Request, handle},
    share_image_files::{DocumentPlace, FoundImage, ImageFolders, ImageRules},
    store::Store,
};

struct NoopEvents;
impl Events for NoopEvents {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

/// A provider that takes pictures and keeps what it was given.
#[derive(Default)]
struct Pictures {
    uploads: Mutex<Vec<ShareUpload>>,
    /// It takes an upload, and the answer is lost.
    fails: std::sync::atomic::AtomicBool,
}

impl Pictures {
    fn last(&self) -> ShareUpload {
        self.uploads.lock().last().unwrap().clone()
    }
}

impl ShareProvider for Pictures {
    fn id(&self) -> &str {
        "pictures"
    }
    fn label(&self) -> &str {
        "Pictures"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::AnyoneWithLink
    }
    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Anyone with the link".into()
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            live_updates: true,
            ..ShareCapabilities::default()
        }
    }
    fn max_image_bytes(&self) -> Option<u64> {
        Some(64 * 1024)
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async { ShareProviderStatus::Ready })
    }
    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let revision = Some(req.revision);
        self.uploads.lock().push(req);
        let fails = self.fails.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            anyhow::ensure!(!fails, "The connection was lost");
            Ok(ShareRemoteResult {
                remote_id: "remote".into(),
                url: "https://shares.example.test/remote".into(),
                revision,
                audience_label: None,
            })
        })
    }
    fn update<'a>(
        &'a self,
        core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        self.publish(core, req)
    }
    fn revoke<'a>(&'a self, _core: &'a Core, _req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

struct Computer {
    core: Core,
    provider: Arc<Pictures>,
    /// The home folder in tests that name one; a temporary folder otherwise.
    home: PathBuf,
    project: PathBuf,
    thread: String,
    _folders: [tempfile::TempDir; 2],
}

impl Computer {
    fn new() -> Result<Self> {
        let (root, home) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let core = Core::new(
            Arc::new(State::new(
                Install {
                    root: root.path().to_path_buf(),
                    resource_dir: root.path().to_path_buf(),
                    system_config_dir: root.path().to_path_buf(),
                    version: "test".into(),
                },
                Store::open(root.path())?,
                Config::default(),
                None,
            )?),
            Arc::new(NoopEvents),
            Arc::new(NoopPlatform),
        );
        let provider = Arc::new(Pictures::default());
        core.state.shares.set_test_providers(vec![provider.clone()]);
        let home_path = real_path(home.path())?;
        let project = home_path.join("project");
        fs_err::create_dir_all(&project)?;
        let mut computer = Self {
            core,
            provider,
            home: home_path,
            thread: String::new(),
            project,
            _folders: [root, home],
        };
        computer.thread = computer.thread_in("Report", &computer.project)?;
        Ok(computer)
    }

    fn thread_in(&self, title: &str, folder: &Path) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let workspace = Workspace {
            cwd: folder.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        self.core.state.store.lock().create(&id, title, workspace)?;
        Ok(id)
    }

    /// Looks `named` up as a picture of a brief of this thread.
    fn find(&self, named: &str) -> std::result::Result<FoundImage, String> {
        self.find_for(named, false)
    }

    fn find_for(&self, named: &str, is_for_peer: bool) -> std::result::Result<FoundImage, String> {
        let place = DocumentPlace {
            thread_id: Some(&self.thread),
            workspace: None,
            document: None,
            is_for_peer,
        };
        self.find_from(place, named)
    }

    fn find_from(
        &self,
        place: DocumentPlace<'_>,
        named: &str,
    ) -> std::result::Result<FoundImage, String> {
        let withheld = {
            let reader = self.core.state.reader.lock();
            let flagged = reader.flagged_threads().unwrap();
            flagged
                .into_iter()
                .map(|(id, _, _)| id)
                .collect::<HashSet<_>>()
        };
        let rules = ImageRules {
            max_bytes: Ok(64 * 1024),
            approved: BTreeSet::new(),
            thumbnails: true,
        };
        let home = Some(self.home.clone());
        let scratch_parent = self.home.join("tmp");
        let folders =
            ImageFolders::at(&self.core, place, &withheld, home, &scratch_parent).unwrap();
        let (place, file) = folders.locate(&self.core, named)?;
        folders.read_picture(&self.core, (&place, &file), &rules, 64 * 1024)
    }

    /// Adds an entry to the transcript of `thread`.
    fn item(&self, thread: &str, body: &Value) -> Result<()> {
        self.core.state.store.lock().conn.execute(
            "INSERT INTO items(thread_id, id, body, seq) \
             SELECT ?1, ?2, ?3, coalesce(max(seq), 0) + 1 FROM items",
            rusqlite::params![thread, Uuid::new_v4().to_string(), body.to_string()],
        )?;
        Ok(())
    }

    async fn share(&self, operation: &str, input: Value) -> Result<Value> {
        handle(
            &self.core,
            Actor::User,
            Request::Workflow {
                thread_id: self.thread.clone(),
                operation: operation.into(),
                input: Some(input),
            },
        )
        .await
    }

    fn brief(&self, text: &str) -> Result<String> {
        let brief = self.core.state.store.lock().create_brief(
            &self.thread,
            json!({"title": "Report", "summary": "Summary", "text": text}),
        )?;
        Ok(brief["id"].as_str().unwrap().to_owned())
    }

    fn edit(&self, brief: &str, text: &str) -> Result<()> {
        let mut store = self.core.state.store.lock();
        let revision = store.plan(brief)?["revision"].clone();
        store.update_brief(
            &self.thread,
            json!({"id": brief, "revision": revision, "text": text}),
        )?;
        Ok(())
    }
}

/// A small picture of one colour, with a location hidden in it.
fn picture(shade: u8) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(8, 8, image::Rgb([shade, 0, 0]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    let mut png = out.into_inner();
    png.splice(33..33, chunk(b"tEXtLocation\0GPS 48.85 2.29"));
    png
}

/// A part of a PNG file: its four-letter kind, then what it holds.
fn chunk(content: &[u8]) -> Vec<u8> {
    let mut crc = flate2::Crc::new();
    crc.update(content);
    let length = u32::try_from(content.len() - 4).unwrap();
    [
        &length.to_be_bytes()[..],
        content,
        &crc.sum().to_be_bytes()[..],
    ]
    .concat()
}

/// A temporary folder a file browser shows: the usual ones start with a dot,
/// and pictures in hidden folders are refused.
fn visible_folder() -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new().prefix("pictures").tempdir()?)
}

/// As the rules compare paths. Windows can also write one with a prefix.
fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(river_pilot_installer::ipc::strip_windows_verbatim)
}

fn put(path: &Path, bytes: &[u8]) {
    fs_err::create_dir_all(path.parent().unwrap()).unwrap();
    fs_err::write(path, bytes).unwrap();
}

#[tokio::test]
async fn where_a_picture_is_decides_whether_it_may_be_shared() -> Result<()> {
    let computer = Computer::new()?;
    let home = &computer.home;
    let named = |inside: &str| {
        let path = home.join(inside);
        put(&path, &picture(1));
        path.to_string_lossy().into_owned()
    };

    let own = computer.find(&named("project/shots/a.png")).unwrap();
    assert!(!own.elsewhere);
    assert_eq!(own.path.replace('\\', "/"), "~/project/shots/a.png");
    assert!(own.thumbnail.unwrap().starts_with("data:image/"));
    assert!(!computer.find("shots/a.png").unwrap().elsewhere);

    let other = named("holiday/b.png");
    assert!(computer.find(&other).unwrap().elsewhere);

    for inside in [
        ".ssh/c.png",
        ".config/app/c.png",
        "notes/.private/c.png",
        "Library/Mail/c.png",
        "project/.git/c.png",
        "project/.secrets/c.png",
    ] {
        let refused = computer.find(&named(inside)).unwrap_err();
        assert_eq!(refused, "It’s in a protected folder.", "{inside}");
    }

    // A thread that works in the whole home folder has no project of its own.
    let wide = Computer {
        thread: computer.thread_in("Wide", home)?,
        ..computer
    };
    assert!(wide.find(&other).unwrap().elsewhere);

    // Nor has one that works among everyone's temporary files.
    let folder = visible_folder()?;
    let temporary = folder.path().join("a.png");
    put(&temporary, &picture(1));
    let wide = Computer {
        thread: wide.thread_in("Temporary", &std::env::temp_dir())?,
        ..wide
    };
    let found = wide.find(&temporary.to_string_lossy()).unwrap();
    assert!(found.elsewhere);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_is_judged_by_where_it_leads() -> Result<()> {
    let computer = Computer::new()?;
    let (home, project) = (&computer.home, &computer.project);
    put(&home.join(".ssh/secret.png"), &picture(1));
    put(&home.join("holiday/b.png"), &picture(2));
    std::os::unix::fs::symlink(home.join(".ssh/secret.png"), project.join("a.png"))?;
    std::os::unix::fs::symlink(home.join("holiday"), project.join("shots"))?;

    let refused = computer.find("a.png").unwrap_err();
    assert_eq!(refused, "It’s in a protected folder.");
    let found = computer.find("shots/b.png").unwrap();
    assert!(found.elsewhere);
    assert_eq!(found.path.replace('\\', "/"), "~/holiday/b.png");
    Ok(())
}

#[tokio::test]
async fn only_a_real_picture_is_shared() -> Result<()> {
    let computer = Computer::new()?;
    let put = |name: &str, bytes: &[u8]| put(&computer.project.join(name), bytes);
    put("notes.png", b"passwords");
    put("page.png", b"<html><svg></svg></html>");
    put(
        "drawing.png",
        b"<svg xmlns='http://www.w3.org/2000/svg'></svg>",
    );
    put("cut.png", &picture(1)[..60]);
    put("large.png", &[picture(1), vec![0; 64 * 1024]].concat());
    // Well formed, but what should be the picture could be anything, and nobody
    // would see it before it is uploaded.
    let fake = [
        b"\x89PNG\r\n\x1a\n".to_vec(),
        chunk(b"IHDR\0\0\0\x08\0\0\0\x08\x08\x02\0\0\0"),
        chunk(b"IDATpasswords"),
        chunk(b"IEND"),
    ];
    put("fake.png", &fake.concat());
    // The box would show only the first of its frames.
    let film = |frames: u8| {
        let mut out = Vec::new();
        let mut gif = image::codecs::gif::GifEncoder::new(&mut out);
        for shade in 0..frames {
            let frame = image::RgbaImage::from_pixel(8, 8, image::Rgba([shade, 0, 0, 255]));
            gif.encode_frame(image::Frame::new(frame)).unwrap();
        }
        drop(gif);
        out
    };
    put("film.gif", &film(2));
    put("still.gif", &film(1));
    // A small first frame, and one of 65,535 pixels a side.
    let mut huge = film(1);
    assert_eq!(huge.pop(), Some(0x3b));
    huge.extend(b"\x2c\0\0\0\0\xff\xff\xff\xff\x80\0\0\0\xff\xff\xff\x02\x01\x2c\0\x3b");
    put("huge.gif", &huge);
    assert_eq!(
        computer.find("still.gif").unwrap().content_type,
        "image/gif"
    );
    let still = picture(1);
    let mut moving = still[..33].to_vec();
    moving.extend(chunk(b"acTL\0\0\0\x01\0\0\0\0"));
    moving.extend(&still[33..]);
    put("film.png", &moving);
    fs_err::create_dir_all(computer.project.join("folder.png"))?;
    // Up from the project to the root, however deep the temporary folder is.
    let up = "../".repeat(computer.project.components().count());
    let system_file = if cfg!(windows) {
        r"C:\Windows\System32\drivers\etc\hosts".to_owned()
    } else {
        format!("{up}etc/passwd")
    };
    for (name, reason) in [
        ("notes.png", "isn’t a PNG"),
        ("page.png", "isn’t a PNG"),
        ("drawing.png", "SVG"),
        ("cut.png", "damaged"),
        ("large.png", "larger than"),
        ("fake.png", "can’t be shown"),
        ("film.gif", "Moving images"),
        ("huge.gif", "Moving images"),
        ("film.png", "Moving images"),
        ("folder.png", "can’t be read"),
        ("absent.png", "missing"),
        (&system_file, "outside this project and your home"),
    ] {
        let refused = computer.find(name).unwrap_err();
        assert!(refused.contains(reason), "{name}: {refused}");
    }
    Ok(())
}

#[tokio::test]
async fn private_threads_and_the_apps_own_data_are_closed() -> Result<()> {
    let computer = Computer::new()?;
    let core = &computer.core;
    let root = real_path(&core.state.root)?;
    let private_folder = computer.home.join("private-work");
    put(&private_folder.join("a.png"), &picture(1));
    let private = computer.thread_in("Private", &private_folder)?;
    let shot = private_folder.join("a.png").to_string_lossy().into_owned();
    assert!(computer.find(&shot).unwrap().elsewhere);
    core.state
        .store
        .lock()
        .set_flag(&private, "private", true)?;
    let refused = computer.find(&shot).unwrap_err();
    assert_eq!(refused, "It’s in a protected folder.");

    // Nor does a project inside that folder open the rest of it.
    let inner = private_folder.join("public");
    put(&inner.join("e.png"), &picture(4));
    let place = DocumentPlace {
        thread_id: Some(&computer.thread_in("Inner", &inner)?),
        workspace: None,
        document: None,
        is_for_peer: false,
    };
    assert!(!computer.find_from(place, "e.png").unwrap().elsewhere);
    let refused = computer.find_from(place, &shot).unwrap_err();
    assert_eq!(refused, "It’s in a protected folder.");

    // A private thread in the same folder does not close the project.
    let beside = computer.thread_in("Beside", &computer.project)?;
    core.state.store.lock().set_flag(&beside, "private", true)?;
    put(&computer.project.join("b.png"), &picture(2));
    assert!(!computer.find("b.png").unwrap().elsewhere);

    let other_capture = root.join("captures").join(&private).join("c.png");
    for path in [other_capture, root.join("other/d.png")] {
        put(&path, &picture(3));
        let refused = computer.find(&path.to_string_lossy()).unwrap_err();
        assert_eq!(refused, "It’s in a protected folder.");
    }
    Ok(())
}

/// A file can be shared from any folder. That folder's pictures belong with it,
/// unless the folder is one whose pictures are never shared.
#[tokio::test]
async fn a_shared_file_opens_no_hidden_or_private_folder() -> Result<()> {
    let computer = Computer::new()?;
    let private_folder = computer.home.join("private-work");
    let private = computer.thread_in("Private", &private_folder)?;
    let store = &computer.core.state.store;
    store.lock().set_flag(&private, "private", true)?;
    // The workspace is the file's own folder when it was opened without a thread.
    let beside = |folder: &Path, is_workspace: bool| {
        put(&folder.join("a.png"), &picture(1));
        let document = folder.join("report.md");
        let place = DocumentPlace {
            thread_id: (!is_workspace).then_some(&*computer.thread),
            workspace: Some(if is_workspace {
                folder
            } else {
                &computer.project
            }),
            document: Some(&document),
            is_for_peer: false,
        };
        computer.find_from(place, "a.png")
    };
    for is_workspace in [false, true] {
        for folder in ["notes", "project/docs"] {
            let found = beside(&computer.home.join(folder), is_workspace).unwrap();
            assert!(!found.elsewhere, "{folder} {is_workspace}");
        }
        for folder in [
            "project/.secrets",
            ".notes/today",
            "Library/App",
            "AppData/Roaming/App",
            "private-work",
            "private-work/docs",
        ] {
            let found = beside(&computer.home.join(folder), is_workspace);
            let refused = found.map(|found| found.path).unwrap_err();
            assert_eq!(
                refused, "It’s in a protected folder.",
                "{folder} {is_workspace}"
            );
        }
    }
    Ok(())
}

/// A document that names the copy River Pilot kept of a picture gets no further
/// than one that names the picture itself.
#[tokio::test]
async fn a_kept_copy_is_judged_by_its_original() -> Result<()> {
    let computer = Computer::new()?;
    let core = &computer.core;
    let private_folder = computer.home.join("private-work");
    fs_err::create_dir_all(&private_folder)?;
    let private = computer.thread_in("Private", &private_folder)?;
    core.state
        .store
        .lock()
        .set_flag(&private, "private", true)?;
    // A folder that is gone stays closed: the copy is still here.
    fs_err::remove_dir_all(&private_folder)?;
    // So do scratch folders, which a restart can take away all at once. The next
    // ones can be in a folder of another name.
    let scratch = "tmp/river-pilot-0123abcd";
    let in_scratch = |thread: &str| {
        let key = river_pilot_harness::tmpdir::key(thread);
        format!("{scratch}/{key}/shot.png")
    };
    let ordinary = computer.thread_in("Ordinary", &computer.project)?;

    let copies = real_path(&core.state.root)?
        .join("captures")
        .join(&computer.thread);
    let find = |name: &str, original: Option<&str>| {
        let copy = copies.join(name);
        put(&copy, &picture(3));
        if let Some(original) = original {
            let original = computer.home.join(original).to_string_lossy().into_owned();
            core.state
                .store
                .lock()
                .conn
                .execute(
                    "INSERT INTO image_captures VALUES(?1, ?2, '', ?2, ?3, '')",
                    rusqlite::params![computer.thread, original, name],
                )
                .unwrap();
        }
        computer.find(&copy.to_string_lossy())
    };
    assert!(!find("a.png", Some("project/a.png")).unwrap().elsewhere);
    assert!(find("b.png", Some("holiday/b.png")).unwrap().elsewhere);
    let shot = find("h.png", Some(&in_scratch(&ordinary)));
    assert!(shot.unwrap().elsewhere);
    // An agent can look at any picture, and the copy of that has no original. Nor
    // does a file further down count as the copy of its name.
    for name in ["c.png", "external/a.png"] {
        let refused = find(name, None).unwrap_err();
        assert_eq!(refused, "It’s in a protected folder.", "{name}");
    }
    for (name, original) in [
        ("d.png", "private-work/d.png"),
        ("e.png", ".ssh/e.png"),
        ("f.png", "project/.secrets/f.png"),
        ("g.png", &in_scratch(&private)),
    ] {
        let refused = find(name, Some(original)).unwrap_err();
        assert_eq!(refused, "It’s in a protected folder.", "{original}");
    }
    Ok(())
}

/// A linked computer may read a thread's project and what the thread showed. A
/// preview must not show it the user's other pictures.
#[tokio::test]
async fn a_linked_computer_gets_only_what_the_thread_showed() -> Result<()> {
    let computer = Computer::new()?;
    let core = &computer.core;
    let shown = computer.home.join("holiday/shown.png");
    let other = computer.home.join("holiday/other.png");
    for path in [&shown, &other, &computer.project.join("own.png")] {
        put(path, &picture(1));
    }
    let named = shown.to_string_lossy().into_owned();
    let text = format!("![Shown]({named})");
    crate::markdown_images::capture(core, &computer.thread, vec![text]).await;

    assert!(!computer.find_for("own.png", true).unwrap().elsewhere);
    assert!(computer.find_for(&named, true).unwrap().elsewhere);
    let named = other.to_string_lossy();
    assert!(computer.find(&named).unwrap().elsewhere);
    let refused = computer.find_for(&named, true).unwrap_err();
    assert!(refused.contains("share from the computer"), "{refused}");
    Ok(())
}

/// The attachments of all threads share one folder. Only the user makes one part
/// of a thread; an agent that writes its name, wherever it can, does not.
#[tokio::test(flavor = "multi_thread")]
async fn another_threads_attachment_is_refused_however_it_is_named() -> Result<()> {
    let computer = Computer::new()?;
    let root = real_path(&computer.core.state.root)?;
    let secret = root.join("attachments/secret.png");
    put(&secret, &picture(1));
    put(&computer.project.join("same.png"), &picture(1));
    let hash = computer.find("same.png").unwrap().sha256;

    let attached = json!([{"path": secret, "name": "secret.png", "mediaType": "image/png"}]);
    let message = json!({"kind": "user", "text": "Look at this", "attachments": attached});
    let other = computer.thread_in("Other", &computer.project)?;
    computer.item(&other, &message)?;
    let text = format!("![Chart]({})\n", secret.display());
    for body in [
        json!({"kind": "assistant", "text": text}),
        json!({"kind": "tool", "name": "create_brief", "input": {"text": text}}),
        json!({"kind": "tool", "attachments": attached}),
        json!({"kind": "user", "text": text}),
        json!({"kind": "user", "from": other, "attachments": attached}),
        json!({"kind": "question", "message": {"questions": [
            {"answer": {"from": other, "attachments": attached}},
        ]}}),
        // Another file of that name, which the user did attach.
        json!({"kind": "user", "attachments": [{"path": computer.project.join("secret.png")}]}),
    ] {
        computer.item(&computer.thread, &body)?;
    }
    put(&computer.project.join("secret.png"), &picture(4));
    let nested = root.join("attachments/more/secret.png");
    put(&nested, &picture(1));
    let body = json!({"kind": "user", "attachments": [{"path": nested}]});
    computer.item(&computer.thread, &body)?;
    let refused = computer.find(&nested.to_string_lossy()).unwrap_err();
    assert_eq!(refused, "It’s in a protected folder.");
    let brief = computer.brief(&text)?;
    let with = |images: Value| {
        json!({
            "provider": "pictures", "targetKind": "brief", "targetRef": brief, "images": images,
        })
    };
    let preview = computer.share("share_preview", with(json!(true))).await?;
    assert_eq!(preview["images"], json!([]));
    assert_eq!(
        preview["leftOut"][0]["reason"],
        "It’s in a protected folder."
    );
    // The window is not what stops it.
    let picked = with(json!({"include": [hash], "leaveOut": []}));
    let refused = computer.share("share_create", picked.clone()).await;
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("changed since you checked"), "{refused}");
    assert!(computer.provider.uploads.lock().is_empty());

    let answer = json!({"questions": [{"answer": {"attachments": attached}}]});
    for body in [message, json!({"kind": "question", "message": answer})] {
        let thread = computer.thread_in("Own", &computer.project)?;
        computer.item(&thread, &body)?;
        let own = Computer {
            core: computer.core.clone(),
            provider: computer.provider.clone(),
            home: computer.home.clone(),
            project: computer.project.clone(),
            thread,
            _folders: [tempfile::tempdir()?, tempfile::tempdir()?],
        };
        assert!(!own.find(&secret.to_string_lossy()).unwrap().elsewhere);
    }
    computer.core.state.agent.shutdown();
    Ok(())
}

/// What was approved for a few people is not approved for everyone, also when the
/// document did not show the picture at the moment the link was widened.
#[tokio::test(flavor = "multi_thread")]
async fn a_wider_link_keeps_no_earlier_approval() -> Result<()> {
    let computer = Computer::new()?;
    put(&computer.project.join("a.png"), &picture(1));
    let hash = computer.find("a.png").unwrap().sha256;
    let briefs = [(); 2].map(|()| computer.brief("![One](a.png)\n").unwrap());
    let share_brief = async |brief: &str, audience: &str, live_sync: bool, images: Value| {
        let input = json!({
            "provider": "pictures", "targetKind": "brief", "targetRef": brief,
            "audienceKind": audience, "liveSync": live_sync, "images": images,
        });
        computer.share("share_create", input).await
    };
    let picked = json!({"include": [hash], "leaveOut": []});
    let [shown, brief] = briefs;
    share_brief(&shown, "org", false, picked.clone()).await?;
    assert_eq!(computer.provider.last().images.len(), 1);
    share_brief(&shown, "anyone_with_link", false, Value::Null).await?;
    let upload = computer.provider.last();
    assert_eq!(upload.images.len(), 0);
    assert_eq!(upload.bytes, b"\\[Image: One\\]\n");

    let share = async |audience: &str, live_sync: bool, images: Value| {
        share_brief(&brief, audience, live_sync, images).await
    };
    let both = json!({"include": [hash], "leaveOut": [hash]});
    let refused = share("org", false, both).await.unwrap_err();
    assert!(refused.to_string().contains("both included and left out"));
    share("org", false, picked.clone()).await?;
    assert_eq!(computer.provider.last().images.len(), 1);

    computer.edit(&brief, "Soon.\n")?;
    let wider = share("anyone_with_link", true, Value::Null).await?;
    let id = wider["share"]["id"].as_str().unwrap();
    let sync = async |text: &str| {
        computer.edit(&brief, text)?;
        crate::artifact_shares::sync_live_share(&computer.core, id).await?;
        let upload = computer.provider.last();
        anyhow::Ok((String::from_utf8(upload.bytes)?, upload.images.len()))
    };
    let (text, images) = sync("Back. ![One](a.png)\n").await?;
    assert_eq!((&*text, images), ("Back. \\[Image: One\\]\n", 0));

    // A picture that was taken out is asked about when it comes back.
    computer
        .share("share_update", json!({"id": id, "images": picked}))
        .await?;
    assert_eq!(computer.provider.last().images.len(), 1);
    assert_eq!(sync("Gone.\n").await?, ("Gone.\n".to_owned(), 0));
    let (text, _) = sync("Back again. ![One](a.png)\n").await?;
    assert_eq!(text, "Gone.\n");
    computer.core.state.agent.shutdown();
    Ok(())
}

/// The user sees each picture first, and exactly what they pick is uploaded:
/// cleaned, under a name that says nothing of the original.
#[tokio::test(flavor = "multi_thread")]
async fn exactly_the_picked_pictures_are_uploaded() -> Result<()> {
    let computer = Computer::new()?;
    let elsewhere = visible_folder()?;
    put(&computer.project.join("a.png"), &picture(1));
    put(&computer.project.join("b.png"), &picture(2));
    put(&elsewhere.path().join("c.png"), &picture(3));
    let text = format!(
        "![One](a.png) ![Two](b.png) ![Three]({}) ![One again](a.png) ![Gone](gone.png)\n",
        elsewhere.path().join("c.png").display()
    );
    let brief = computer.brief(&text)?;
    let with = |images: Value| json!({"provider": "pictures", "targetKind": "brief", "targetRef": brief, "images": images});

    let preview = computer.share("share_preview", with(json!(true))).await?;
    let images = preview["images"].as_array().unwrap();
    let field = |name: &str| {
        images
            .iter()
            .map(|image| image[name].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(field("alt"), ["One", "Two", "Three"]);
    assert_eq!(field("picked"), [true, true, false]);
    assert_eq!(field("isNew"), [true, true, true]);
    assert_eq!(preview["leftOut"][0]["alt"], "Gone");
    assert_eq!(preview["leftOut"].as_array().unwrap().len(), 1);
    assert!(computer.provider.uploads.lock().is_empty());
    let [one, two, three] = &field("sha256")[..] else {
        panic!("{preview}")
    };

    // One that is not what the user saw, or that they did not see, stops the
    // whole share.
    for (include, leave_out) in [
        (json!([one, "0".repeat(64)]), json!([two, three])),
        (json!([one]), json!([two])),
    ] {
        let stale = with(json!({"include": include, "leaveOut": leave_out}));
        let refused = computer.share("share_create", stale).await.unwrap_err();
        assert!(refused.to_string().contains("changed since you checked"));
    }
    assert!(computer.provider.uploads.lock().is_empty());

    let picked = with(json!({"include": [one, three], "leaveOut": [two]}));
    computer.share("share_create", picked).await?;
    let upload = computer.provider.last();
    let hashes: Vec<&str> = upload.images.iter().map(|i| i.sha256.as_str()).collect();
    assert_eq!(hashes, [one.as_str().unwrap(), three.as_str().unwrap()]);
    for (index, image) in upload.images.iter().enumerate() {
        assert!(image.name.starts_with(&format!("image-00{}-", index + 1)));
        assert!(!image.bytes.windows(3).any(|bytes| bytes == b"GPS"));
        image::load_from_memory(&image.bytes)?;
    }
    let linked = upload.text_with_image_links(|name| format!("https://host.test/{name}"))?;
    let (first, third) = (&upload.images[0].name, &upload.images[1].name);
    assert_eq!(
        linked,
        format!(
            "![One](https://host.test/{first}) \\[Image: Two\\] ![Three](https://host.test/{third}) \
             ![One again](https://host.test/{first}) \\[Image: Gone\\]\n"
        )
    );
    computer.core.state.agent.shutdown();
    Ok(())
}

/// A live link stays as the user approved it until they have looked at a new or
/// changed picture. One shared before links could hold pictures stays text.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_with_a_new_or_changed_picture_waits() -> Result<()> {
    let computer = Computer::new()?;
    let (a, b) = (
        computer.project.join("a.png"),
        computer.project.join("b.png"),
    );
    put(&a, &picture(1));
    put(&b, &picture(2));
    let brief = computer.brief("![One](a.png)\n")?;
    let target = json!({
        "provider": "pictures", "targetKind": "brief", "targetRef": brief, "liveSync": true,
    });

    // An earlier window cannot offer pictures, so it is told of each.
    let preview = computer.share("share_preview", target.clone()).await?;
    let reason = &preview["leftOut"][0]["reason"];
    assert_eq!(reason, "Update River Pilot to include it.");
    let share = computer.share("share_create", target.clone()).await?["share"].clone();
    let id = share["id"].as_str().unwrap();
    let sync = async |text: &str| {
        computer.edit(&brief, text)?;
        crate::artifact_shares::sync_live_share(&computer.core, id).await?;
        let upload = computer.provider.last();
        anyhow::Ok((String::from_utf8(upload.bytes)?, upload.images.len()))
    };
    let (text, images) = sync("Edited. ![One](a.png)\n").await?;
    assert_eq!((&*text, images), ("Edited. \\[Image: One\\]\n", 0));

    let hashes = async || -> Result<Vec<(String, bool)>> {
        let mut input = target.clone();
        input["images"] = json!(true);
        input["shareId"] = json!(id);
        let preview = computer.share("share_preview", input).await?;
        let images = preview["images"].as_array().unwrap().iter();
        let hash = |i: &Value| i["sha256"].as_str().unwrap().to_owned();
        Ok(images.map(|i| (hash(i), i["isNew"] == true)).collect())
    };
    let update = async |include: &[&String], leave_out: &[&String]| {
        let images = json!({"include": include, "leaveOut": leave_out});
        let input = json!({"id": id, "images": images});
        computer.share("share_update", input).await
    };
    let held = async || -> Result<Value> {
        let input = json!({"targetKind": "brief", "targetRef": brief});
        let list = computer.share("share_list", input).await?;
        Ok(list["shares"][0]["liveSyncError"].clone())
    };

    // The same text with a picture is another link.
    let [(one, true)] = &hashes().await?[..] else {
        panic!("one new picture")
    };
    update(&[one], &[]).await?;
    assert_eq!(computer.provider.last().images.len(), 1);
    let (text, images) = sync("Again. ![One](a.png)\n").await?;
    assert!(text.starts_with("Again. ![One](image-001-"), "{text}");
    assert_eq!(images, 1);

    let (text, _) = sync("New. ![One](a.png) ![Two](b.png)\n").await?;
    assert!(text.starts_with("Again."), "{text}");
    assert!(
        held()
            .await?
            .as_str()
            .unwrap()
            .contains("shows a new image")
    );
    let [(_, false), (two, true)] = &hashes().await?[..] else {
        panic!("one known and one new picture")
    };
    update(&[one], &[two]).await?;
    assert_eq!(held().await?, Value::Null);
    let text = String::from_utf8(computer.provider.last().bytes)?;
    assert!(text.contains("\\[Image: Two\\]"), "{text}");

    // Other content under a name they approved is another picture, also when the
    // text is the same.
    put(&a, &picture(9));
    crate::artifact_shares::sync_live_share(&computer.core, id).await?;
    assert!(held().await?.is_string());
    let (text, _) = sync("Changed. ![One](a.png)\n").await?;
    assert!(text.starts_with("New."), "{text}");
    assert!(held().await?.is_string());
    computer.core.state.agent.shutdown();
    Ok(())
}

/// A program can be writing a picture just when the document changes.
#[tokio::test]
async fn a_picture_that_cannot_be_read_for_a_moment_stays_in_the_link() -> Result<()> {
    use std::time::Duration;
    let computer = Computer::new()?;
    let shares = &computer.core.state.shares;
    shares.set_debounce_for_test(Duration::from_millis(300));
    let (path, whole) = (computer.project.join("a.png"), picture(1));
    put(&path, &whole);
    let found = computer.find("a.png").unwrap();
    let brief = computer.brief("![One](a.png)\n")?;
    let input = json!({
        "provider": "pictures", "targetKind": "brief", "targetRef": brief, "liveSync": true,
        "images": {"include": [found.sha256], "leaveOut": []},
    });
    let share = computer.share("share_create", input).await?["share"].clone();
    assert_eq!(computer.provider.last().images.len(), 1);

    put(&path, &whole[..whole.len() / 2]);
    computer.edit(&brief, "Later. ![One](a.png)\n")?;
    let sync =
        crate::artifact_shares::sync_live_share(&computer.core, share["id"].as_str().unwrap());
    let finish = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        put(&path, &whole);
    };
    let (synced, ()) = tokio::join!(sync, finish);
    synced?;
    let upload = computer.provider.last();
    let text = String::from_utf8(upload.bytes)?;
    assert!(text.starts_with("Later. ![One](image-001-"), "{text}");
    assert_eq!(upload.images.len(), 1);
    computer.core.state.agent.shutdown();
    Ok(())
}

/// Pictures can change without the document. Those the user approved are sent
/// again; one they have not seen is not taken for what the link holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_follows_pictures_that_change_without_the_text() -> Result<()> {
    let computer = Computer::new()?;
    let file = |name: &str| computer.project.join(name);
    let show = |a: u8, b: u8| {
        put(&file("a.png"), &picture(a));
        put(&file("b.png"), &picture(b));
        let hash = |name: &str| computer.find(name).unwrap().sha256;
        [hash("a.png"), hash("b.png")]
    };
    let both = show(1, 2);
    let brief = computer.brief("![One](a.png) ![Two](b.png)\n")?;
    let share = computer
        .share(
            "share_create",
            json!({
                "provider": "pictures", "targetKind": "brief", "targetRef": brief,
                "liveSync": true, "images": {"include": both, "leaveOut": []},
            }),
        )
        .await?["share"]
        .clone();
    let id = share["id"].as_str().unwrap();
    let sent = || {
        let uploads = computer.provider.uploads.lock();
        let images = uploads.last().unwrap().images.iter();
        let hashes: Vec<_> = images.map(|image| image.sha256.clone()).collect();
        (uploads.len(), hashes)
    };
    let sync = async || crate::artifact_shares::sync_live_share(&computer.core, id).await;
    let update = async || computer.share("share_update", json!({"id": id})).await;
    let preview = async |images: Value| {
        let input = json!({
            "provider": "pictures", "targetKind": "brief", "targetRef": brief,
            "shareId": id, "images": images,
        });
        computer.share("share_preview", input).await
    };
    assert_eq!(sent(), (1, both.to_vec()));
    assert_eq!(preview(json!(true)).await?["isBehind"], false);
    // An earlier window cannot pick. Its update sends what was picked, so its
    // preview must not say that these are left out.
    assert_eq!(preview(Value::Null).await?["leftOut"], json!([]));
    sync().await?;
    update().await?;
    assert_eq!(sent().0, 1);

    let swapped = show(2, 1);
    sync().await?;
    assert_eq!(sent(), (2, swapped.to_vec()));
    let back = show(1, 2);
    assert_eq!(preview(json!(true)).await?["isBehind"], true);
    update().await?;
    assert_eq!(sent(), (3, back.to_vec()));

    show(1, 5);
    let refused = update().await.unwrap_err().to_string();
    assert!(refused.contains("changed since you checked"), "{refused}");
    assert_eq!(sent().0, 3);
    computer.core.state.agent.shutdown();
    Ok(())
}

/// An update can fail after the provider took it. The link may then show a picture
/// the user takes back, so their earlier choice has to be sent again.
#[tokio::test]
async fn an_update_whose_answer_was_lost_can_be_taken_back() -> Result<()> {
    use std::sync::atomic::Ordering;
    let computer = Computer::new()?;
    put(&computer.project.join("a.png"), &picture(1));
    let hash = computer.find("a.png").unwrap().sha256;
    let brief = computer.brief("![One](a.png)\n")?;
    let target = json!({"provider": "pictures", "targetKind": "brief", "targetRef": brief});
    let with = |input: &Value, images: Value| {
        let mut input = input.clone();
        input["images"] = images;
        input
    };
    let left_out = json!({"include": [], "leaveOut": [hash]});
    let created = with(&target, left_out.clone());
    let share = computer.share("share_create", created).await?["share"].clone();
    assert!(computer.provider.last().images.is_empty());

    computer.provider.fails.store(true, Ordering::SeqCst);
    let update = json!({"id": share["id"]});
    let included = with(&update, json!({"include": [hash], "leaveOut": []}));
    computer.share("share_update", included).await.unwrap_err();
    assert_eq!(computer.provider.last().images.len(), 1);
    computer.provider.fails.store(false, Ordering::SeqCst);

    let mut preview = with(&target, json!(true));
    preview["shareId"] = share["id"].clone();
    let before = computer.share("share_preview", preview.clone()).await?;
    assert_eq!(before["isBehind"], true);
    let taken_back = with(&update, left_out);
    computer.share("share_update", taken_back.clone()).await?;
    let upload = computer.provider.last();
    assert!(upload.images.is_empty() && upload.had_images);

    // From then on it is a link like any other.
    let after = computer.share("share_preview", preview).await?;
    assert_eq!(after["isBehind"], false);
    let sent = computer.provider.uploads.lock().len();
    computer.share("share_update", taken_back).await?;
    assert_eq!(computer.provider.uploads.lock().len(), sent);
    computer.core.state.agent.shutdown();
    Ok(())
}

/// The version before gists could hold images reads what it knows of `images_json`,
/// finds that it would send other text, and does so at its next start. That would
/// take the images out of a link nobody touched.
#[tokio::test]
async fn an_earlier_version_leaves_a_link_with_images_alone() -> Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Earlier {
        #[serde(flatten)]
        choices: crate::artifact_shares::ImageChoices,
        sent_sha256: String,
        revision: u64,
    }
    let computer = Computer::new()?;
    put(&computer.project.join("a.png"), &picture(1));
    let hash = computer.find("a.png").unwrap().sha256;
    let brief = computer.brief("![One](a.png)\n")?;
    let target = json!({"provider": "pictures", "targetKind": "brief", "targetRef": brief});
    let mut input = target.clone();
    input["images"] = json!({"include": [hash], "leaveOut": []});
    let share = computer.share("share_create", input).await?["share"].clone();
    let kept: String = computer.core.state.store.lock().conn.query_row(
        "SELECT images_json FROM artifact_shares",
        [],
        |row| row.get(0),
    )?;
    // It takes a record it cannot read for a link whose images nobody was asked about,
    // and that is behind only once its document changes.
    assert!(serde_json::from_str::<Earlier>(&kept).is_err(), "{kept}");

    // What it saved itself still counts here.
    let mut earlier: Value = serde_json::from_str(&kept)?;
    let sent = earlier.as_object_mut().unwrap().remove("sent").unwrap();
    earlier["sentSha256"] = sent.clone();
    earlier.as_object_mut().unwrap().remove("hadImages");
    let read: Earlier = serde_json::from_value(earlier.clone())?;
    assert!(read.choices.include.contains(&hash));
    assert_eq!((json!(read.sent_sha256), read.revision), (sent, 1));
    computer.core.state.store.lock().conn.execute(
        "UPDATE artifact_shares SET images_json = ?1",
        [earlier.to_string()],
    )?;
    let mut preview = target;
    preview["images"] = json!(true);
    preview["shareId"] = share["id"].clone();
    let preview = computer.share("share_preview", preview).await?;
    assert_eq!(preview["isBehind"], false);
    assert_eq!(preview["images"][0]["isNew"], false);
    computer.core.state.agent.shutdown();
    Ok(())
}

/// An earlier version knows nothing of pictures. What it did to a link in the
/// meantime ends what the user approved for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_ends_when_an_earlier_version_changed_the_link() -> Result<()> {
    let computer = Computer::new()?;
    put(&computer.project.join("a.png"), &picture(1));
    let hash = computer.find("a.png").unwrap().sha256;
    let brief = computer.brief("![One](a.png)\n")?;
    let target = json!({
        "provider": "pictures", "targetKind": "brief", "targetRef": brief,
        "audienceKind": "org",
        "images": {"include": [hash], "leaveOut": []},
    });
    let share = computer.share("share_create", target).await?["share"].clone();
    let id = share["id"].as_str().unwrap();
    assert_eq!(computer.provider.last().images.len(), 1);
    // The earlier version runs while this one does not. So the link is live only from
    // here on: making a live one starts a sync, which could still be running.
    computer.core.state.store.lock().conn.execute(
        "UPDATE artifact_shares SET audience_kind = 'anyone_with_link', live_sync = 1, \
         revision = revision + 1 WHERE id = ?1",
        [id],
    )?;
    computer.edit(&brief, "Edited. ![One](a.png)\n")?;
    crate::artifact_shares::sync_live_share(&computer.core, id).await?;
    let upload = computer.provider.last();
    assert_eq!(upload.bytes, b"Edited. \\[Image: One\\]\n");
    // That it held images is no approval, and stays known, also after a failure.
    assert!(upload.images.is_empty() && upload.had_images);
    for fails in [true, false] {
        let failing = &computer.provider.fails;
        failing.store(fails, std::sync::atomic::Ordering::SeqCst);
        computer.edit(&brief, &format!("Edited again, {fails}.\n"))?;
        let synced = crate::artifact_shares::sync_live_share(&computer.core, id).await;
        assert_eq!(synced.is_err(), fails);
        assert!(computer.provider.last().had_images);
    }
    computer.core.state.agent.shutdown();
    Ok(())
}

/// An agent sends no picture the user did not choose for that link, and says
/// which ones a reader does not see.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_never_adds_a_picture() -> Result<()> {
    let computer = Computer::new()?;
    put(&computer.project.join("a.png"), &picture(1));
    let brief = computer.brief("![One](a.png)\n")?;
    {
        let store = computer.core.state.store.lock();
        let mut thread = store.thread(&computer.thread)?;
        thread.active_turn = true;
        store.save_thread(&thread)?;
    }
    let call = json!({
        "op": "publish", "provider": "pictures", "target_kind": "brief", "target_ref": brief,
    });
    let (core, thread) = (&computer.core, &computer.thread);
    let publish = || {
        let tool = crate::tools::SHARE_ARTIFACT;
        crate::workflow::execute_in_turn(core, thread, tool, call.clone(), None)
    };
    let refusal = || crate::artifact_shares::agent_share_refusal(core, thread, &call);
    let card = || crate::artifact_shares::enrich_approval_arguments(core, thread, call.clone());

    assert_eq!(refusal().await, None);
    let reason = &card().await["imagesLeftOut"][0]["reason"];
    assert_eq!(reason, "You can include it from Share.");
    let published = publish().await?;
    assert!(computer.provider.last().images.is_empty());
    assert_eq!(published["imagesLeftOut"][0]["alt"], "One");

    // Once the user includes it, the agent's next update keeps it.
    let input = json!({
        "provider": "pictures", "targetKind": "brief", "targetRef": brief, "images": true,
    });
    let preview = computer.share("share_preview", input).await?;
    let one = &preview["images"][0]["sha256"];
    let input = json!({
        "id": published["share"]["id"], "images": {"include": [one], "leaveOut": []},
    });
    computer.share("share_update", input).await?;
    computer.edit(&brief, "Edited. ![One](a.png)\n")?;
    assert_eq!(card().await["imagesLeftOut"], json!([]));
    let published = publish().await?;
    assert_eq!(computer.provider.last().images.len(), 1);
    assert_eq!(published["imagesLeftOut"], json!([]));

    put(&computer.project.join("a.png"), &picture(7));
    let refused = refusal().await.unwrap();
    assert!(refused.contains("has not checked"), "{refused}");
    publish().await.unwrap_err();
    computer.core.state.agent.shutdown();
    Ok(())
}
