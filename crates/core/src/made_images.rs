//! Pictures a shell command made while it ran, kept beside the thread so its
//! transcript shows them where the command ran: a render, a screenshot, a
//! generated asset. Only a picture the command names (in the command or its
//! output) and that was written while the command ran counts, so listing a
//! folder of old pictures shows none of them. Each is copied, as a viewed
//! image is (`agent::record_viewed_image`): the transcript keeps what the
//! command made even after the file is written again or removed.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sha2::Digest;

/// The tools whose calls run a shell command.
pub const SHELL_TOOLS: [&str; 2] = ["bash", "shell"];
/// At most this many pictures are kept for one command.
pub const MAX_KEPT: usize = 4;
/// At most this many named paths are looked at for one command, first named first.
pub const MAX_NAMED: usize = 16;
/// The largest picture kept.
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// File systems round modification times: a file this much older than the
/// call's start still counts as written by it.
const CLOCK_SLACK: Duration = Duration::from_secs(2);

/// A picture a command made, read from `path`.
#[derive(Debug, PartialEq, Eq)]
pub struct Made {
    pub path: PathBuf,
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
}

/// The picture files `command` and its `output` name, each once, in the order
/// named and at most `MAX_NAMED`: a path ending in a raster image extension.
/// A URL or a glob is not a file the command made.
pub fn named_images(command: &str, output: &str) -> Vec<String> {
    let mut named: Vec<String> = Vec::new();
    for text in [command, output] {
        for word in text.split(|c: char| c.is_whitespace() || "\"'`()[]{}<>,;=|&".contains(c)) {
            let word = word.trim_end_matches(['.', ':', '!', '?']);
            let word = word.strip_prefix("file://").unwrap_or(word);
            if is_image_name(word) && !named.iter().any(|seen| seen == word) {
                named.push(word.to_owned());
                if named.len() == MAX_NAMED {
                    return named;
                }
            }
        }
    }
    named
}

fn is_image_name(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    let stem = [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .find_map(|extension| lower.strip_suffix(extension));
    stem.is_some_and(|stem| !stem.is_empty() && !stem.ends_with('/'))
        && !word.contains("://")
        && !word.contains(['*', '?', '$'])
}

/// The pictures among `named` written at or after `since`, read: each a
/// regular file of at most `MAX_BYTES` whose bytes are a PNG, JPEG, GIF or
/// WebP image, at most `MAX_KEPT` of them. A relative path is the
/// workspace's, and `~/` the home folder's.
pub fn made_since(
    workspace: &Path,
    home: Option<&Path>,
    since: SystemTime,
    named: &[String],
) -> Vec<Made> {
    let mut made = Vec::new();
    let mut seen = HashSet::new();
    for name in named {
        let path = match (name.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            (Some(_), None) => continue,
            (None, _) => workspace.join(name),
        };
        let Ok(real) = fs_err::canonicalize(&path) else {
            continue;
        };
        if !seen.insert(real.clone()) {
            continue;
        }
        let Some(bytes) = read_made(&real, since) else {
            continue;
        };
        let Some(media_type) = sniff(&bytes) else {
            continue;
        };
        made.push(Made {
            path: real,
            media_type,
            bytes,
        });
        if made.len() == MAX_KEPT {
            break;
        }
    }
    made
}

/// The bytes of `path` when it is a regular file written since `since`, of at most `MAX_BYTES`.
fn read_made(path: &Path, since: SystemTime) -> Option<Vec<u8>> {
    let metadata = fs_err::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_BYTES {
        return None;
    }
    if metadata.modified().ok()? + CLOCK_SLACK < since {
        return None;
    }
    let mut bytes = Vec::new();
    // A file still growing is read only up to the limit, and then refused.
    fs_err::File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_BYTES).then_some(bytes)
}

/// The image type `bytes` hold, read from their first bytes, never from a file's name.
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// The name of the copy of call `call_id`'s `index`th picture in the thread's
/// captures directory: a hash, as a viewed image's is, since the call ID is
/// the provider's and may hold anything.
pub fn copy_name(call_id: &str, index: usize, media_type: &str) -> String {
    let extension = match media_type {
        "image/jpeg" => "jpeg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    let digest = sha2::Sha256::digest(format!("{call_id}\0{index}").as_bytes());
    format!("made-{}.{extension}", hex::encode(&digest[..16]))
}

/// Copies `made` into `directory`, which the caller has made, and returns
/// each copy's transcript attachment, named as the file the command wrote.
pub fn keep(
    directory: &Path,
    call_id: &str,
    made: &[Made],
) -> anyhow::Result<Vec<crate::model::Attachment>> {
    made.iter()
        .enumerate()
        .map(|(index, image)| {
            let path = directory.join(copy_name(call_id, index, image.media_type));
            anyhow::ensure!(
                path.parent() == Some(directory),
                "made image path {} escaped {}",
                path.display(),
                directory.display()
            );
            fs_err::write(&path, &image.bytes)?;
            Ok(crate::model::Attachment {
                path: path.to_string_lossy().into_owned(),
                name: image.path.file_name().map_or_else(
                    || copy_name(call_id, index, image.media_type),
                    |name| name.to_string_lossy().into_owned(),
                ),
                media_type: image.media_type.to_owned(),
            })
        })
        .collect()
}
