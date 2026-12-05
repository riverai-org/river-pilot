use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

use crate::store::Store;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JournalActor {
    Human,
    Thread(String),
    System,
    Unknown,
}

impl JournalActor {
    fn parts(&self) -> (&str, Option<&str>) {
        match self {
            Self::Human => ("human", None),
            Self::Thread(id) => ("thread", Some(id)),
            Self::System => ("system", None),
            Self::Unknown => ("unknown", None),
        }
    }

    fn from_parts(kind: String, thread: Option<String>) -> Result<Self> {
        match (kind.as_str(), thread) {
            ("human", None) => Ok(Self::Human),
            ("thread", Some(id)) => Ok(Self::Thread(id)),
            ("system", None) => Ok(Self::System),
            ("unknown", None) => Ok(Self::Unknown),
            (kind, thread) => bail!("Invalid journal actor: kind={kind}, thread={thread:?}"),
        }
    }
}

pub(crate) fn schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS journal_actor(singleton INTEGER PRIMARY KEY CHECK(singleton=1), kind TEXT NOT NULL, thread_id TEXT);
        INSERT OR IGNORE INTO journal_actor VALUES(1,'unknown',NULL);
        CREATE TEMP TABLE IF NOT EXISTS local_host(host TEXT NOT NULL);
        CREATE TEMP TABLE IF NOT EXISTS retirement_actor(thread_id TEXT PRIMARY KEY, kind TEXT NOT NULL, actor_thread TEXT);
        DROP TRIGGER IF EXISTS main.journal_thread_placement;
        DROP TRIGGER IF EXISTS main.journal_thread_warp;
        CREATE TEMP TRIGGER IF NOT EXISTS journal_attribution AFTER INSERT ON main.journal
        BEGIN
            UPDATE journal SET data=json_set(new.data,
                '$.actorKind',CASE
                    WHEN json_type(new.data,'$.actorKind') IS NOT NULL THEN json_extract(new.data,'$.actorKind')
                    WHEN json_type(new.data,'$.actorThread')='text' THEN 'thread'
                    WHEN json_type(new.data,'$.actorThread') IS NOT NULL THEN 'unknown'
                    ELSE (SELECT kind FROM journal_actor WHERE singleton=1) END,
                '$.actorThread',CASE
                    WHEN json_type(new.data,'$.actorThread') IS NOT NULL THEN json_extract(new.data,'$.actorThread')
                    WHEN json_type(new.data,'$.actorKind') IS NOT NULL THEN NULL
                    ELSE (SELECT thread_id FROM journal_actor WHERE singleton=1) END)
            WHERE id=new.id;
        END;
        CREATE TEMP TRIGGER IF NOT EXISTS journal_thread_placement AFTER UPDATE OF body ON main.threads
        WHEN json_extract(old.body,'$.placement') IS NOT json_extract(new.body,'$.placement')
            AND json_extract(new.body,'$.host') IN (SELECT host FROM local_host)
        BEGIN
            INSERT INTO journal(thread_id,kind,text,data) VALUES(new.id,'settings','Placement changed',json_object('id',new.id,'placement',json_extract(new.body,'$.placement')));
        END;
        CREATE TEMP TRIGGER IF NOT EXISTS journal_thread_warp AFTER UPDATE OF body ON main.threads
        WHEN json_extract(old.body,'$.warp') IS NOT json_extract(new.body,'$.warp')
            AND (json_extract(new.body,'$.warp') IS NOT NULL OR EXISTS (SELECT 1 FROM warps WHERE id=json_extract(old.body,'$.warp')))
            AND json_extract(new.body,'$.host') IN (SELECT host FROM local_host)
        BEGIN
            INSERT INTO journal(thread_id,kind,text,data) VALUES(new.id,'warp','Warp changed',json_object('id',new.id,'warp',json_extract(new.body,'$.warp'),'warpName',(SELECT json_extract(body,'$.name') FROM warps WHERE id=json_extract(new.body,'$.warp'))));
        END;
        CREATE TEMP TRIGGER IF NOT EXISTS capture_retirement_actor AFTER UPDATE OF body ON main.threads
        WHEN json_extract(new.body,'$.retireOnIdle')=1 AND json_extract(old.body,'$.retireOnIdle') IS NOT 1
        BEGIN
            INSERT OR REPLACE INTO retirement_actor SELECT new.id,kind,thread_id FROM journal_actor WHERE singleton=1;
        END;
        CREATE TEMP TRIGGER IF NOT EXISTS clear_retirement_actor AFTER UPDATE OF body ON main.threads
        WHEN json_extract(old.body,'$.retireOnIdle')=1 AND json_extract(new.body,'$.retireOnIdle') IS NOT 1
        BEGIN
            DELETE FROM retirement_actor WHERE thread_id=new.id;
        END;",
    )
    .context("Creating journal attribution context and lifecycle triggers")
}

impl Store {
    pub(crate) fn with_journal_actor<T>(
        &mut self,
        actor: JournalActor,
        write: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = self.conn.query_row(
            "SELECT kind,thread_id FROM journal_actor WHERE singleton=1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?;
        let (kind, thread) = actor.parts();
        self.conn.execute(
            "UPDATE journal_actor SET kind=?1,thread_id=?2 WHERE singleton=1",
            params![kind, thread],
        )?;
        let outcome = catch_unwind(AssertUnwindSafe(|| write(self)));
        let restored = self
            .conn
            .execute(
                "UPDATE journal_actor SET kind=?1,thread_id=?2 WHERE singleton=1",
                params![previous.0, previous.1],
            )
            .context("Restoring journal actor after scoped write");
        match outcome {
            Ok(result) => {
                restored?;
                result
            }
            Err(panic) => {
                if let Err(error) = restored {
                    tracing::error!("{error:#}");
                }
                resume_unwind(panic)
            }
        }
    }

    pub(crate) fn retirement_journal_actor(&self, id: &str) -> Result<JournalActor> {
        let actor = self
            .conn
            .query_row(
                "SELECT kind,actor_thread FROM retirement_actor WHERE thread_id=?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        match actor {
            Some((kind, thread)) => JournalActor::from_parts(kind, thread),
            None => Ok(JournalActor::Unknown),
        }
    }
}
