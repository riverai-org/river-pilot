//! The user's theme files: `themes/*.json` in River Pilot's config folder on this
//! machine. The window names no path; it is handed each file's text, or why
//! there is none, and reads the text itself. A file is at most `MAX_BYTES`
//! and the folder's first `MAX_FILES` by name are listed, so nothing a user
//! or an agent leaves there can stall the window.

use std::{
    fs, io,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::Serialize;

const MAX_BYTES: u64 = 64 * 1024;
const MAX_FILES: usize = 64;

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Problem {
    TooLarge,
    Unreadable,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Content {
    Text(String),
    Problem(Problem),
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ThemeFile {
    name: String,
    #[serde(flatten)]
    content: Content,
}

#[derive(Serialize)]
pub struct Listing {
    folder: String,
    files: Vec<ThemeFile>,
}

fn folder() -> PathBuf {
    river_pilot_core::config::directory().join("themes")
}

/// At most `MAX_BYTES` of `path`, read once: a file that grows after it is
/// measured is still cut off there.
fn read(path: &Path) -> Content {
    let mut bytes = Vec::new();
    let read =
        fs::File::open(path).and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes));
    match read {
        Ok(_) if bytes.len() as u64 > MAX_BYTES => Content::Problem(Problem::TooLarge),
        Ok(_) => {
            String::from_utf8(bytes).map_or(Content::Problem(Problem::Unreadable), Content::Text)
        }
        Err(_) => Content::Problem(Problem::Unreadable),
    }
}

/// The `.json` files directly in `folder`, by name. A folder that is not
/// there has no themes.
fn list(folder: &Path) -> io::Result<Vec<ThemeFile>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // A link to a file counts: a themes folder is often kept elsewhere.
        let is_file = fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_file());
        if is_file && name.ends_with(".json") && !name.starts_with('.') {
            names.push(name);
        }
    }
    names.sort();
    names.truncate(MAX_FILES);
    Ok(names
        .into_iter()
        .map(|name| ThemeFile {
            content: read(&folder.join(&name)),
            name,
        })
        .collect())
}

/// Every theme file in the themes folder: its text, or why it has none.
#[tauri::command]
pub async fn user_themes() -> Result<Listing, String> {
    tokio::task::spawn_blocking(|| -> Result<Listing> {
        let folder = folder();
        let files =
            list(&folder).with_context(|| format!("listing themes in {}", folder.display()))?;
        Ok(Listing {
            folder: folder.display().to_string(),
            files,
        })
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| format!("{error:#}"))
}

/// Opens the themes folder in the file manager, making it first.
#[tauri::command]
pub fn open_themes_folder() -> Result<(), String> {
    let folder = folder();
    fs::create_dir_all(&folder)
        .with_context(|| format!("creating {}", folder.display()))
        .and_then(|()| {
            tauri_plugin_opener::open_path(&folder, None::<&str>)
                .with_context(|| format!("opening {}", folder.display()))
        })
        .map_err(|error| format!("{error:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(name: &str, text: &str) -> ThemeFile {
        ThemeFile {
            name: name.into(),
            content: Content::Text(text.into()),
        }
    }

    fn problem(name: &str, problem: Problem) -> ThemeFile {
        ThemeFile {
            name: name.into(),
            content: Content::Problem(problem),
        }
    }

    #[test]
    fn a_folder_that_is_not_there_has_no_themes() -> Result<()> {
        let home = tempfile::tempdir()?;
        assert_eq!(list(&home.path().join("themes"))?, []);
        Ok(())
    }

    #[test]
    fn lists_json_files_by_name_and_says_why_one_has_no_text() -> Result<()> {
        let home = tempfile::tempdir()?;
        let folder = home.path().join("themes");
        fs::create_dir_all(folder.join("nested.json"))?;
        fs::write(folder.join("nested.json").join("inside.json"), "{}")?;
        fs::write(folder.join("dusk.json"), r#"{"name":"Dusk"}"#)?;
        fs::write(folder.join("broken.json"), "{ not json")?;
        fs::write(folder.join("binary.json"), [0xff, 0xfe, 0x00])?;
        fs::write(folder.join("huge.json"), vec![b' '; MAX_BYTES as usize + 1])?;
        fs::write(folder.join("full.json"), vec![b' '; MAX_BYTES as usize])?;
        fs::write(folder.join("notes.txt"), "not a theme")?;
        fs::write(folder.join(".hidden.json"), "{}")?;
        // What a link points at is read under the same cap, wherever it is.
        fs::write(home.path().join("elsewhere"), "{}")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.path().join("elsewhere"), folder.join("linked.json"))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.path().join("gone"), folder.join("dangling.json"))?;

        let listed = list(&folder)?;
        let mut expected = vec![
            problem("binary.json", Problem::Unreadable),
            // The window decides what is a theme; the host only hands over text.
            text("broken.json", "{ not json"),
            text("dusk.json", r#"{"name":"Dusk"}"#),
            text("full.json", &" ".repeat(MAX_BYTES as usize)),
            problem("huge.json", Problem::TooLarge),
        ];
        if cfg!(unix) {
            expected.push(text("linked.json", "{}"));
        }
        assert_eq!(listed, expected);
        Ok(())
    }

    #[test]
    fn lists_no_more_than_the_cap() -> Result<()> {
        let home = tempfile::tempdir()?;
        for at in 0..MAX_FILES + 5 {
            fs::write(home.path().join(format!("{at:03}.json")), "{}")?;
        }
        let listed = list(home.path())?;
        assert_eq!(listed.len(), MAX_FILES);
        assert_eq!(
            listed.last().map(|file| file.name.as_str()),
            Some("063.json")
        );
        Ok(())
    }

    #[test]
    fn the_window_reads_text_or_a_problem_under_one_name() -> Result<()> {
        assert_eq!(
            serde_json::to_value([text("a.json", "{}"), problem("b.json", Problem::TooLarge)])?,
            serde_json::json!([
                { "name": "a.json", "text": "{}" },
                { "name": "b.json", "problem": "too_large" },
            ])
        );
        Ok(())
    }
}
