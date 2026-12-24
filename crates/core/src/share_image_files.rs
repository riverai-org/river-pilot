//! Finds the pictures a shared document shows, decides which may leave this
//! computer, and cleans them.
//!
//! A document can name any file, and an agent may have written it from a page
//! it did not control, so a name is never enough. The file must be a picture
//! by its content, in a folder its reader would expect, reached by the path
//! it really has; and what the user approves is the content they saw
//! ([`FoundImage::sha256`]), not the name.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::Read as _,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use river_pilot_harness::{Class, policy::ProtectedDirs, tmpdir};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    app::Core,
    artifact_shares::ShareImage,
    files, markdown_images, session,
    share_paths::{LocalImage, Names},
};

/// Also for a private thread's folder: that it is one is not for an agent or
/// another computer to learn.
const PROTECTED: &str = "It’s in a protected folder.";

/// Pixels along one side, and bytes to hold them: enough for a photo of 100
/// megapixels, and not for a small file that unpacks without end.
const LARGEST_PICTURE: (u32, u64) = (16_384, 512 * 1024 * 1024);

/// A picture that may be uploaded once the user approves it.
#[derive(Clone, Debug)]
pub(crate) struct FoundImage {
    pub(crate) content_type: &'static str,
    /// Of the cleaned file: what the user approves.
    pub(crate) sha256: String,
    pub(crate) size: usize,
    /// The file, for the user to read.
    pub(crate) path: String,
    /// It is outside the project and the thread's own folders, so it is
    /// uploaded only if the user picks it.
    pub(crate) elsewhere: bool,
    /// A small copy to show, when asked for.
    pub(crate) thumbnail: Option<String>,
    /// The cleaned file, if it is approved.
    pub(crate) bytes: Option<Arc<Vec<u8>>>,
}

/// Where one document's pictures may come from.
pub(crate) struct ImageFolders {
    root: PathBuf,
    thread_id: Option<String>,
    /// The folder relative paths start from.
    base: String,
    /// The project and the scratch folder of the document's thread.
    own: Vec<PathBuf>,
    /// The folder of a shared file, whose pictures belong with it. Unlike `own` it
    /// opens nothing that is hidden or withheld.
    beside: Vec<PathBuf>,
    thread_tmpdir: Option<PathBuf>,
    /// Folders of private and restricted threads.
    withheld: Vec<PathBuf>,
    /// The folder all scratch folders are in, and what theirs are called there. The
    /// one between can be gone, or have a new name.
    withheld_scratch: (PathBuf, HashSet<String>),
    home: Option<PathBuf>,
    /// The system's folders for temporary files.
    temporary: Vec<PathBuf>,
    protected: ProtectedDirs,
    is_for_peer: bool,
}

/// Which pictures a share may hold, and how much of them to keep.
#[derive(Clone, Debug)]
pub(crate) struct ImageRules {
    /// The most bytes the provider takes in one file, or why it takes none.
    pub(crate) max_bytes: std::result::Result<u64, String>,
    /// By [`FoundImage::sha256`].
    pub(crate) approved: BTreeSet<String>,
    pub(crate) thumbnails: bool,
}

fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(river_pilot_installer::ipc::strip_windows_verbatim)
}

impl ImageFolders {
    fn read(core: &Core, place: DocumentPlace<'_>, withheld: &HashSet<String>) -> Result<Self> {
        let home = crate::machine::home_dir().and_then(|home| real_path(Path::new(&home)).ok());
        let scratch_parent = crate::agent::tmpdir_parent(core);
        Self::at(core, place, withheld, home, &scratch_parent)
    }

    pub(crate) fn at(
        core: &Core,
        place: DocumentPlace<'_>,
        withheld: &HashSet<String>,
        home: Option<PathBuf>,
        scratch_parent: &Path,
    ) -> Result<Self> {
        let DocumentPlace {
            thread_id,
            workspace,
            document,
            is_for_peer,
        } = place;
        let scratch = tmpdir::existing_root(scratch_parent, &crate::agent::tmpdir_record(core));
        let scratch_of = |id: &str| Some(scratch.as_ref()?.join(tmpdir::key(id)));
        let mut withheld_folders = Vec::new();
        let thread_folder = {
            let reader = core.state.reader.lock();
            let folder_of = |id: &str| -> Result<Option<PathBuf>> {
                let cwd = reader.find_thread(id)?.map(|thread| thread.cwd);
                Ok(cwd.filter(|cwd| !cwd.is_empty()).map(PathBuf::from))
            };
            for id in withheld {
                withheld_folders.extend(folder_of(id)?);
            }
            thread_id.map(folder_of).transpose()?.flatten()
        };
        let workspace = workspace.or(thread_folder.as_deref());
        let thread_tmpdir = thread_id.and_then(scratch_of);
        let document_folder = document.and_then(Path::parent);
        // A project that is the whole home folder, or holds it, says nothing
        // about what belongs with a document.
        // Nor does one for everyone's temporary files.
        let temporary: Vec<PathBuf> = [std::env::temp_dir(), PathBuf::from("/tmp")]
            .iter()
            .filter_map(|folder| real_path(folder).ok())
            .filter(|folder| folder.parent().is_some())
            .collect();
        let is_project = |folder: &PathBuf| {
            let holds = |inside: &PathBuf| inside.starts_with(folder);
            folder.parent().is_some() && !home.iter().chain(&temporary).any(holds)
        };
        let root_of = |folder: &Path| {
            river_pilot_harness::policy::workspace_root(folder)
                .map(river_pilot_installer::ipc::strip_windows_verbatim)
                .ok()
        };
        let scratch = thread_tmpdir.as_deref();
        let own: Vec<PathBuf> = [
            thread_folder.as_deref().and_then(root_of),
            scratch.and_then(|folder| real_path(folder).ok()),
        ]
        .into_iter()
        .flatten()
        .filter(is_project)
        .collect();
        // For a file shared without a thread, the workspace is its own folder.
        let beside = [
            workspace.and_then(root_of),
            document_folder.map(Path::to_path_buf),
        ]
        .into_iter()
        .flatten()
        .filter(is_project)
        .collect();
        let withheld_folders = withheld_folders
            .iter()
            // Also one that is gone: a copy of a picture in it can be left.
            .filter_map(|folder| session::resolve_for_confinement(folder).ok())
            .filter(is_project)
            .collect();
        Ok(Self {
            root: real_path(&core.state.root).unwrap_or_else(|_| core.state.root.clone()),
            thread_id: thread_id.map(str::to_owned),
            base: document_folder
                .or(workspace)
                .map(|folder| folder.to_string_lossy().into_owned())
                .unwrap_or_default(),
            own,
            beside,
            thread_tmpdir,
            withheld: withheld_folders,
            withheld_scratch: (
                session::resolve_for_confinement(scratch_parent)?,
                withheld
                    .iter()
                    .map(|id| tmpdir::key(id).to_owned())
                    .collect(),
            ),
            temporary,
            home,
            is_for_peer,
            protected: core.state.shares.protected_dirs(),
        })
    }

    /// The file `named` leads to, and where the picture in it is from: the same,
    /// but for a copy River Pilot kept.
    pub(crate) fn locate(
        &self,
        core: &Core,
        named: &str,
    ) -> std::result::Result<(PathBuf, PathBuf), String> {
        let path =
            markdown_images::resolve_ref_path(named, &self.base, self.thread_tmpdir.as_deref());
        if !path.is_absolute() {
            return Err("The file is missing.".to_owned());
        }
        // Where it really is decides, so a link inside the project does not
        // bring in a file from outside.
        match real_path(&path) {
            // A linked computer may read a thread's project, and the copies of
            // what the thread showed, but not the rest of this one.
            Ok(real) if self.is_for_peer && self.is_elsewhere(core, &real)? => Ok(self
                .captured(core, named, &path)
                .ok()
                .flatten()
                .filter(|(original, _)| *original == real)
                .ok_or(
                    "It’s outside this project. To include it, share from the computer it’s on.",
                )?),
            Ok(real) => Ok((real.clone(), real)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(self
                .captured(core, named, &path)
                .ok()
                .flatten()
                .ok_or("The file is missing.")?),
            Err(_) => Err("The file can’t be read.".to_owned()),
        }
    }

    /// The picture in `file`, which is from `place`, or why it cannot be
    /// included, in words for the user.
    pub(crate) fn read_picture(
        &self,
        core: &Core,
        (place, file): (&Path, &Path),
        rules: &ImageRules,
        max_bytes: u64,
    ) -> std::result::Result<FoundImage, String> {
        let elsewhere = self.is_elsewhere(core, place)?;
        let bytes = read_exact_file(file, max_bytes)?;
        let content_type = match files::image_type(&bytes) {
            Some("image/svg+xml") => return Err("SVG drawings can’t be included yet.".to_owned()),
            Some(content_type) => content_type,
            None => return Err("It isn’t a PNG, JPEG, GIF or WebP image.".to_owned()),
        };
        let bytes = crate::image_metadata::strip_image_metadata(&bytes, content_type)
            .map_err(|_| "The file is damaged.")?;
        // The user approves what they see, so it must be a picture that can be
        // shown, not just a file that starts like one.
        let unseen = "It can’t be shown here, so you couldn’t check it.";
        let picture = files::decode_image(&bytes, LARGEST_PICTURE).ok_or(unseen)?;
        let thumbnail = match rules.thumbnails {
            true => Some(files::image_preview_data_url(picture).ok_or(unseen)?),
            false => None,
        };
        if files::is_moving(&bytes, content_type) {
            return Err("Moving images can’t be included yet.".to_owned());
        }
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let approved = rules.approved.contains(&sha256);
        Ok(FoundImage {
            content_type,
            size: bytes.len(),
            path: self.display(place),
            elsewhere,
            thumbnail,
            bytes: approved.then(|| Arc::new(bytes)),
            sha256,
        })
    }

    fn display(&self, file: &Path) -> String {
        let in_home = self.home.as_ref().and_then(|home| {
            let inside = file.strip_prefix(home).ok()?;
            Some(Path::new("~").join(inside))
        });
        in_home.as_deref().unwrap_or(file).display().to_string()
    }

    /// Whether `file` is outside the document's own folders, or why it may
    /// not be shared from where it is.
    fn is_elsewhere(&self, core: &Core, file: &Path) -> std::result::Result<bool, String> {
        let is_withheld = |folder: &PathBuf| {
            // Threads often share one checkout: what is in it is the project's.
            let is_own = |own: &PathBuf| own.starts_with(folder) && file.starts_with(own);
            file.starts_with(folder) && !self.own.iter().any(is_own)
        };
        let (scratch_parent, keys) = &self.withheld_scratch;
        let in_scratch = file.strip_prefix(scratch_parent).ok();
        let key = in_scratch.and_then(|inside| inside.components().nth(1)?.as_os_str().to_str());
        if self.withheld.iter().any(is_withheld) || key.is_some_and(|key| keys.contains(key)) {
            return Err(PROTECTED.to_owned());
        }
        if session::has_git_metadata_component(file) {
            return Err(PROTECTED.to_owned());
        }
        // River Pilot's own data is closed but for what this thread put there.
        if file.starts_with(&self.root)
            && session::managed_worktree_root(file, &self.root).is_none()
        {
            let thread = self.thread_id.as_deref().unwrap_or_default();
            if file.parent() == Some(&self.root.join("captures").join(thread)) {
                return self.is_capture_elsewhere(core, file);
            }
            let is_scratch =
                |folder: &PathBuf| real_path(folder).is_ok_and(|folder| file.starts_with(folder));
            let is_own = self.thread_tmpdir.as_ref().is_some_and(is_scratch)
                || self.is_attached(core, file).unwrap_or(false);
            return is_own.then_some(false).ok_or(PROTECTED.to_owned());
        }
        let restricted = file.to_str().is_none_or(|file| {
            river_pilot_harness::policy::classify_write_path(
                Path::new(&self.base),
                None,
                file,
                Class::Edit,
                &self.protected,
            ) == Class::RestrictedEdit
        });
        if restricted || self.protected.is_sensitive_path(file) {
            return Err(PROTECTED.to_owned());
        }
        // Settings, keys and other programs' data live in folders a file
        // browser hides, also inside a project.
        let is_shown = |inside: &Path| {
            let mut parts = inside.components();
            !parts.any(|part| part.as_os_str().to_string_lossy().starts_with('.'))
        };
        let inside = |folder: &PathBuf| file.strip_prefix(folder).is_ok_and(is_shown);
        if self.own.iter().any(inside) {
            return Ok(false);
        }
        let visible = |inside: &Path| {
            let first = inside.components().next();
            let is_data = first
                .is_some_and(|part| part.as_os_str() == "Library" || part.as_os_str() == "AppData");
            is_shown(inside) && !is_data
        };
        let from = |folder: &PathBuf| file.strip_prefix(folder).ok();
        // On Windows this is a hidden folder in the home folder.
        let is_temporary = self.temporary.iter().filter_map(from).any(visible);
        let in_home = self.home.as_ref().and_then(from);
        // A file can be shared from any folder, and that opens no hidden one: the
        // whole path counts, not only what is below the file's folder.
        let roots = self.temporary.iter().chain(&self.home);
        let nearest = roots
            .filter_map(from)
            .min_by_key(|path| path.as_os_str().len());
        if self.beside.iter().any(|folder| file.starts_with(folder))
            && visible(nearest.unwrap_or(file))
        {
            return Ok(false);
        }
        match in_home {
            _ if is_temporary => Ok(true),
            Some(inside) if visible(inside) => Ok(true),
            Some(_) => Err(PROTECTED.to_owned()),
            None => Err("It’s outside this project and your home folder.".to_owned()),
        }
    }

    /// Whether the user attached `file` to a message or an answer in this thread.
    /// That its name is written somewhere is not enough: an agent can write it,
    /// and every thread's attachments share a folder.
    fn is_attached(&self, core: &Core, file: &Path) -> Result<bool> {
        if file.parent() != Some(&self.root.join("attachments")) {
            return Ok(false);
        }
        let name = file.file_name().and_then(|name| name.to_str());
        let name = name.context("Attachment name is not UTF-8")?;
        let reader = core.state.reader.lock();
        let mut items = reader.conn.prepare_cached(
            "SELECT body FROM items WHERE thread_id = ?1 AND instr(body, ?2) > 0 \
             AND json_extract(body, '$.kind') IN ('user', 'question')",
        )?;
        let bodies =
            items.query_map(params![self.thread_id, name], |row| row.get::<_, String>(0))?;
        for body in bodies {
            let item: Value = serde_json::from_str(&body?)?;
            let answers = item["message"]["questions"]
                .as_array()
                .into_iter()
                .flatten();
            // What another thread sent or answered names that thread.
            let from_user = answers
                .map(|question| &question["answer"])
                .chain([&item])
                .filter(|entry| entry["from"].is_null());
            let is_it = |attachment: &Value| {
                let path = attachment["path"].as_str().unwrap_or_default();
                let path = crate::snapshot::current_attachment_path(path);
                real_path(Path::new(&path)).is_ok_and(|path| path == file)
            };
            if from_user
                .filter_map(|entry| entry["attachments"].as_array())
                .flatten()
                .any(is_it)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The same as [`Self::is_elsewhere`] for a copy kept in this thread's
    /// folder: the place of what it was copied from decides. A copy of what an
    /// agent looked at has no record of that place, which can be any.
    fn is_capture_elsewhere(&self, core: &Core, file: &Path) -> std::result::Result<bool, String> {
        let originals = || -> Result<Vec<String>> {
            let name = file.file_name().and_then(|name| name.to_str());
            let reader = core.state.reader.lock();
            let mut rows = reader.conn.prepare_cached(
                "SELECT DISTINCT canonical_path FROM image_captures \
                 WHERE thread_id = ?1 AND capture_name = ?2",
            )?;
            let rows = rows.query_map(params![self.thread_id, name], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let originals = originals().map_err(|_| "The file can’t be read.")?;
        if originals.is_empty() {
            return Err(PROTECTED.to_owned());
        }
        let mut elsewhere = false;
        for original in originals {
            let original = Path::new(&original);
            // A copy is never made of a copy.
            if original.starts_with(self.root.join("captures")) {
                return Err(PROTECTED.to_owned());
            }
            elsewhere |= self.is_elsewhere(core, original)?;
        }
        Ok(elsewhere)
    }

    /// The copy River Pilot kept when this thread first showed a picture that
    /// is gone now, and where the original was.
    fn captured(
        &self,
        core: &Core,
        named: &str,
        path: &Path,
    ) -> Result<Option<(PathBuf, PathBuf)>> {
        let resolved = session::resolve_for_confinement(path)?;
        let row: Option<(String, String)> = core
            .state
            .reader
            .lock()
            .conn
            .query_row(
                "SELECT canonical_path, capture_name FROM image_captures \
                 WHERE thread_id = ?1 AND ((ref_path = ?2 AND cwd = ?3) OR canonical_path = ?4) \
                 ORDER BY captured_at DESC LIMIT 1",
                params![self.thread_id, named, self.base, resolved.to_string_lossy()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (Some((original, name)), Some(thread_id)) = (row, &self.thread_id) else {
            return Ok(None);
        };
        let mut parts = Path::new(&name).components();
        if !matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return Ok(None);
        }
        let copy = self.root.join("captures").join(thread_id).join(name);
        Ok(Some((PathBuf::from(original), copy)))
    }
}

/// Reads `path` without following a link anywhere on the way, and only if
/// the file opened is still the one at `path`.
fn read_exact_file(path: &Path, max_bytes: u64) -> std::result::Result<Vec<u8>, String> {
    let unreadable = |_| "The file can’t be read.".to_owned();
    let (file, metadata) = files::open_canonical_file(path, "Image").map_err(unreadable)?;
    if !crate::artifact_shares::is_opened_at(&file, path) {
        return Err("The file can’t be read.".to_owned());
    }
    let mut bytes = Vec::new();
    if metadata.len() <= max_bytes {
        file.take(max_bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| unreadable(error.into()))?;
    }
    if metadata.len() > max_bytes || bytes.len() as u64 > max_bytes {
        return Err(format!(
            "It’s larger than {} MB, the most one file in this link can be.",
            max_bytes / (1024 * 1024)
        ));
    }
    Ok(bytes)
}

/// A document's place on this computer, which its pictures are looked up from.
#[derive(Clone, Copy)]
pub(crate) struct DocumentPlace<'a> {
    pub(crate) thread_id: Option<&'a str>,
    pub(crate) workspace: Option<&'a Path>,
    /// The shared file, for a document that is one.
    pub(crate) document: Option<&'a Path>,
    /// The share was asked for on a linked computer.
    pub(crate) is_for_peer: bool,
}

/// What a link holds of a document, and what became of each of its pictures.
#[derive(Default)]
pub(crate) struct PublishedDocument {
    pub(crate) bytes: Vec<u8>,
    /// Uploaded with it, in the order the document first shows them.
    pub(crate) images: Vec<ShareImage>,
    /// Where `bytes` names one of `images`.
    pub(crate) image_slots: Vec<std::ops::Range<usize>>,
    pub(crate) pictures: Vec<Picture>,
}

#[derive(Clone, Debug)]
pub(crate) struct Picture {
    pub(crate) image: LocalImage,
    /// Or why it cannot be included, in words for the user.
    pub(crate) found: std::result::Result<Arc<FoundImage>, String>,
}

/// Writes `markdown` for a link, with the pictures `rules` allows.
pub(crate) fn publish_document(
    core: &Core,
    names: &Names,
    markdown: &str,
    place: DocumentPlace<'_>,
    withheld: &HashSet<String>,
    rules: &ImageRules,
) -> Result<PublishedDocument> {
    let folders = match &rules.max_bytes {
        Ok(max_bytes) => Ok((ImageFolders::read(core, place, withheld)?, *max_bytes)),
        Err(reason) => Err(reason.clone()),
    };
    // Each file is read once, however the document spells its path.
    let mut read = HashMap::new();
    let mut images: Vec<ShareImage> = Vec::new();
    let mut pictures = Vec::new();
    let (text, image_slots) = names.without_local_files(markdown, |image| {
        let found = folders
            .as_ref()
            .map_err(String::clone)
            .and_then(|(folders, max_bytes)| {
                let (place, file) = folders.locate(core, &image.path)?;
                read.entry((place, file))
                    .or_insert_with_key(|(place, file)| {
                        folders
                            .read_picture(core, (place, file), rules, *max_bytes)
                            .map(Arc::new)
                    })
                    .clone()
            });
        let name = found.as_ref().ok().and_then(|file| {
            let known = images.iter().find(|image| image.sha256 == file.sha256);
            if let Some(known) = known {
                return Some(known.name.clone());
            }
            // The name says nothing of the original.
            let name = format!(
                "image-{:03}-{}.{}",
                images.len() + 1,
                &file.sha256[..12],
                markdown_images::mime_extension(file.content_type)
            );
            images.push(ShareImage {
                name: name.clone(),
                content_type: file.content_type,
                sha256: file.sha256.clone(),
                bytes: file.bytes.clone()?,
            });
            Some(name)
        });
        pictures.push(Picture { image, found });
        name
    });
    Ok(PublishedDocument {
        bytes: text.into_bytes(),
        images,
        image_slots,
        pictures,
    })
}
