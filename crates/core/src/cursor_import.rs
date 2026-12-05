use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use river_pilot_harness::import::{Candidate, Source};
use rusqlite::{Connection, OpenFlags, OptionalExtension};

pub fn name_sessions(candidates: &mut [Candidate], database: &Path) -> Result<()> {
    if !candidates
        .iter()
        .any(|candidate| candidate.source == Source::Cursor)
    {
        return Ok(());
    }
    let connection = if database
        .try_exists()
        .with_context(|| format!("checking Cursor session database {}", database.display()))?
    {
        let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening Cursor session database {}", database.display()))?;
        connection.busy_timeout(Duration::from_millis(250))?;
        Some(connection)
    } else {
        None
    };
    let mut names = connection
        .as_ref()
        .map(|connection| {
            connection.prepare(
                "SELECT json_extract(value, '$.name') FROM composerHeaders WHERE composerId = ?1",
            )
        })
        .transpose()
        .with_context(|| format!("reading Cursor session names from {}", database.display()))?;
    for candidate in candidates
        .iter_mut()
        .filter(|candidate| candidate.source == Source::Cursor)
    {
        let id = Path::new(&candidate.path)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .context("Cursor transcript has no session ID")?;
        let name: Option<String> = match &mut names {
            Some(names) => names
                .query_row([id], |row| row.get::<_, Option<String>>(0))
                .optional()
                .with_context(|| {
                    format!("reading Cursor session {id} from {}", database.display())
                })?
                .flatten(),
            None => None,
        };
        candidate.title = name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "Untitled Cursor session ({})",
                    id.chars().take(8).collect::<String>()
                )
            });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn candidate(source: Source, id: &str) -> Candidate {
        Candidate {
            source,
            path: format!("/transcripts/{id}/{id}.jsonl"),
            cwd: None,
            title: "First prompt, not the session name".to_owned(),
            modified: String::new(),
        }
    }

    fn database(path: &Path) -> Connection {
        let connection = Connection::open(path).unwrap();
        connection
            .execute(
                "CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, value TEXT)",
                [],
            )
            .unwrap();
        connection
    }

    #[test]
    fn reads_full_session_names_by_id_without_writing_to_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        let connection = database(&path);
        let name = "名前 — résumé ".repeat(12);
        connection
            .execute(
                "INSERT INTO composerHeaders VALUES (?1, ?2)",
                ("named-session", json!({ "name": name }).to_string()),
            )
            .unwrap();
        drop(connection);
        let before = fs_err::read(&path).unwrap();
        let mut candidates = vec![
            candidate(Source::Cursor, "named-session"),
            candidate(Source::Codex, "named-session"),
            candidate(Source::Claude, "named-session"),
        ];
        let other_sources = candidates[1..].to_vec();
        name_sessions(&mut candidates, &path).unwrap();
        assert_eq!(candidates[0].title, name);
        assert_eq!(candidates[1..], other_sources);
        assert_eq!(fs_err::read(&path).unwrap(), before);
    }

    #[test]
    fn missing_or_blank_names_use_session_ids_instead_of_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        let connection = database(&path);
        connection
            .execute(
                "INSERT INTO composerHeaders VALUES (?1, ?2)",
                ("blank-id", json!({ "name": "  " }).to_string()),
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO composerHeaders VALUES (?1, ?2)",
                ("no-name", "{}"),
            )
            .unwrap();
        let mut candidates = vec![
            candidate(Source::Cursor, "missing-id"),
            candidate(Source::Cursor, "blank-id"),
            candidate(Source::Cursor, "no-name"),
        ];
        name_sessions(&mut candidates, &path).unwrap();
        assert_eq!(candidates[0].title, "Untitled Cursor session (missing-)");
        assert_eq!(candidates[1].title, "Untitled Cursor session (blank-id)");
        assert_eq!(candidates[2].title, "Untitled Cursor session (no-name)");
    }

    #[test]
    fn absent_database_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        let mut candidates = vec![candidate(Source::Cursor, "missing-id")];
        name_sessions(&mut candidates, &path).unwrap();
        assert_eq!(candidates[0].title, "Untitled Cursor session (missing-)");
        assert!(!path.exists());
    }

    #[test]
    fn invalid_database_is_reported_instead_of_returning_prompt_titles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.vscdb");
        fs_err::write(&path, "not a database").unwrap();
        let mut candidates = vec![candidate(Source::Cursor, "session-id")];
        let error = name_sessions(&mut candidates, &path).unwrap_err();
        assert!(format!("{error:#}").contains(&path.display().to_string()));
        assert!(name_sessions(&mut [candidate(Source::Codex, "session-id")], &path).is_ok());
    }
}
