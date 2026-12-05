use std::path::Path;

use anyhow::Result;

use crate::memory::{
    ActionOp, Actor, ActorRecord, Author, Class, Context, Create, Dream, Dreamed, Edit, Entry,
    Exposure, HumanAction, Kind, Memory, Note, Op, Participation, Recall, Scope, Status, Supersede,
    TARGET_BYTES, Who, ceiling_bytes, now, participation,
};

fn open(root: &Path) -> Result<Memory> {
    Memory::open(root, ceiling_bytes([200_000]))
}

fn approval(text: &str, scope: Scope) -> HumanAction {
    let mut action = HumanAction::new(ActionOp::Approve);
    action.text = text.to_owned();
    action.scope = scope;
    action.source_thread = Some("thread-a".to_owned());
    action.source_item = Some("item-1".to_owned());
    action
}

fn user_said(thread: &str, item: &str) -> Author {
    Author::human(Some(thread), Some(item))
}

fn agent(thread: &str) -> Actor {
    Actor::Agent {
        thread: thread.to_owned(),
        item: Some("call-1".to_owned()),
    }
}

fn create(key: &str, text: &str) -> Create {
    Create {
        idempotency_key: key.to_owned(),
        kind: Kind::Fact,
        scope: Scope::Global,
        text: text.to_owned(),
        importance: 5,
        evidence: Vec::new(),
        replaces: None,
        proposes_directive: false,
    }
}

fn human(op: ActionOp) -> Actor {
    Actor::Human(HumanAction::new(op))
}

#[test]
fn a_directive_round_trips_through_the_files_and_is_injected_everywhere_in_scope() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval(
            "Use the LLM gateway, not OpenRouter, for evals and RL judging.",
            Scope::Global,
        ),
        Kind::Rule,
        user_said("thread-a", "item-1"),
        None,
    )?;
    assert_eq!(note.class, Class::Directive);
    assert_eq!(note.status, Status::Verified);
    assert_eq!(note.author.who, Who::Human);
    assert_eq!(note.revision, 1);
    let action = memory
        .action(note.approved_by.as_deref().unwrap())?
        .unwrap();
    assert_eq!(action.note.as_deref(), Some(note.id.as_str()));
    assert_eq!(action.text, note.text);

    let file = root
        .path()
        .join("memory/notes")
        .join(format!("{}.md", note.id));
    let text = fs_err::read_to_string(&file)?;
    assert!(text.starts_with("+++\n"), "{text}");
    assert!(text.ends_with("RL judging.\n"), "{text}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs_err::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    assert_eq!(
        fs_err::metadata(root.path().join("memory/journal.jsonl"))?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs_err::metadata(root.path().join("memory/notes"))?
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    let other_thread = Context {
        repo: Some("/elsewhere/.git".into()),
        warp: Some("w2".into()),
    };
    let rendered = memory.snapshot().render(&other_thread);
    assert!(rendered.text.contains("[global]"), "{}", rendered.text);
    assert!(rendered.text.contains("thread thread-a, item item-1"));
    assert!(rendered.text.contains("not OpenRouter"));
    assert_eq!(rendered.injected, vec![note.id.clone()]);
    assert!(!rendered.over_target);

    let reopened = open(root.path())?;
    let snapshot = reopened.snapshot();
    assert_eq!(snapshot.notes.len(), 1);
    assert_eq!(snapshot.notes[0], note);
    assert!(root.path().join("memory/index.json").exists());
    assert!(root.path().join("memory/MEMORY.md").exists());
    Ok(())
}

#[test]
fn scopes_select_what_a_thread_sees() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let global = memory.approve_directive(
        approval("global rule", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    let repo = memory.approve_directive(
        approval("repo rule", Scope::Repo("/r/.git".into())),
        Kind::Rule,
        user_said("t", "2"),
        None,
    )?;
    let warp = memory.approve_directive(
        approval("warp rule", Scope::Warp("w1".into())),
        Kind::Rule,
        user_said("t", "3"),
        None,
    )?;
    let snapshot = memory.snapshot();
    let ids = |context: Context| snapshot.render(&context).injected;
    assert_eq!(ids(Context::default()), vec![global.id.clone()]);
    assert_eq!(
        ids(Context {
            repo: Some("/r/.git".into()),
            warp: None
        }),
        vec![global.id.clone(), repo.id.clone()]
    );
    assert_eq!(
        ids(Context {
            repo: Some("/other/.git".into()),
            warp: Some("w1".into())
        }),
        vec![global.id.clone(), warp.id.clone()]
    );
    assert_eq!(Scope::parse("repo:/r/.git")?, Scope::Repo("/r/.git".into()));
    assert_eq!(Scope::parse("")?, Scope::Global);
    assert!(Scope::parse("team:x").is_err());
    assert_eq!(
        serde_json::to_value(Scope::Warp("w1".into()))?,
        serde_json::json!("warp:w1")
    );
    Ok(())
}

#[test]
fn creates_are_idempotent_and_edits_are_revision_checked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let first = memory.remember(&agent("t1"), create("k1", "the build takes ten minutes"))?;
    let retry = memory.remember(&agent("t1"), create("k1", "the build takes ten minutes"))?;
    assert_eq!(
        first, retry,
        "a retry of a committed create returns the same note"
    );
    assert_eq!(memory.snapshot().notes.len(), 1);
    assert_eq!(first.status, Status::Candidate);
    assert_eq!(first.author, Author::agent("t1", Some("call-1")));

    let edited = memory.edit(
        &agent("t1"),
        &first.id,
        1,
        Edit {
            text: Some("the build takes twelve minutes".into()),
            ..Edit::default()
        },
    )?;
    assert_eq!(edited.revision, 2);
    let stale = memory
        .edit(
            &agent("t1"),
            &first.id,
            1,
            Edit {
                importance: Some(7),
                ..Edit::default()
            },
        )
        .unwrap_err();
    assert!(format!("{stale:#}").contains("revision 2"), "{stale:#}");
    assert_eq!(memory.snapshot().note(&first.id).unwrap().importance, 5);

    let journal = memory.journal()?;
    assert_eq!(journal.len(), 2);
    assert_eq!(journal[0].op, Op::Create);
    let key = journal[0].idempotency_key.as_deref().unwrap();
    assert_ne!(
        key, "k1",
        "the journal keeps a digest of a key, never its text"
    );
    assert_eq!(key.len(), 64);
    assert_eq!(journal[1].op, Op::Edit);
    assert_eq!(journal[1].revision_before, Some(1));
    assert_eq!(journal[1].revision_after, Some(2));
    assert_eq!(
        journal[1].before.as_ref().unwrap().text,
        "the build takes ten minutes"
    );
    assert_eq!(
        journal[1].after.as_ref().unwrap().text,
        "the build takes twelve minutes"
    );
    Ok(())
}

#[test]
fn concurrent_creates_and_a_human_edit_do_not_contend_on_each_other() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = std::sync::Arc::new(open(root.path())?);
    let seed = memory.approve_directive(
        approval("seed", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    let threads: Vec<_> = (0..8)
        .map(|index| {
            let memory = memory.clone();
            std::thread::spawn(move || -> Result<()> {
                for n in 0..5 {
                    memory.remember(
                        &agent(&format!("t{index}")),
                        create(&format!("k{index}-{n}"), &format!("note {index}-{n}")),
                    )?;
                }
                Ok(())
            })
        })
        .collect();
    let mut edit = HumanAction::new(ActionOp::Edit);
    edit.text = "seed, edited".into();
    let edited = memory.edit(
        &Actor::Human(edit),
        &seed.id,
        1,
        Edit {
            text: Some("seed, edited".into()),
            ..Edit::default()
        },
    )?;
    for thread in threads {
        thread.join().unwrap()?;
    }
    assert_eq!(edited.revision, 2);
    let snapshot = memory.snapshot();
    assert_eq!(snapshot.notes.len(), 41);
    assert_eq!(snapshot.revision, 42);
    let reopened = open(root.path())?;
    assert_eq!(reopened.snapshot().notes.len(), 41);
    assert_eq!(reopened.journal()?.len(), 42);
    Ok(())
}

#[test]
fn a_journal_tail_the_note_files_missed_is_replayed_and_a_torn_line_is_dropped() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("remember me", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    let edited = memory.edit(
        &human(ActionOp::Edit),
        &note.id,
        1,
        Edit {
            text: Some("remember me, revised".into()),
            ..Edit::default()
        },
    )?;
    drop(memory);
    // The crash: the journal committed the edit, the note file still holds
    // revision 1, and a later append was cut mid-line.
    let file = root
        .path()
        .join("memory/notes")
        .join(format!("{}.md", note.id));
    fs_err::write(&file, note.file_text()?)?;
    let journal = root.path().join("memory/journal.jsonl");
    let mut text = fs_err::read_to_string(&journal)?;
    text.push_str("{\"op_id\":\"torn\",\"batch_id\":\"x\",\"at\":\"\"");
    fs_err::write(&journal, &text)?;

    let reopened = open(root.path())?;
    let snapshot = reopened.snapshot();
    assert_eq!(snapshot.notes.len(), 1);
    assert_eq!(snapshot.notes[0], edited);
    assert_eq!(fs_err::read_to_string(&file)?, edited.file_text()?);
    let entries = reopened.journal()?;
    assert_eq!(entries.len(), 2, "the torn line is gone");
    assert!(
        fs_err::read_to_string(&journal)?.ends_with('\n'),
        "the next append starts a clean line"
    );
    // And the store keeps working after the repair.
    let again = reopened.remember(&agent("t"), create("k", "after the crash"))?;
    assert_eq!(reopened.journal()?.len(), 3);
    assert_eq!(reopened.snapshot().note(&again.id), Some(&again));
    Ok(())
}

#[test]
fn the_store_opens_when_its_derived_index_cannot_be_written_and_the_next_change_writes_it()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("remember me", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    drop(memory);
    // Nothing renames onto a non-empty directory, not even root.
    let index = root.path().join("memory/index.json");
    fs_err::remove_file(&index)?;
    fs_err::create_dir_all(index.join("blocked"))?;

    let reopened = open(root.path())?;
    assert_eq!(reopened.snapshot().notes, vec![note]);

    fs_err::remove_dir_all(&index)?;
    reopened.remember(&agent("t"), create("k", "after the disk recovered"))?;
    let written: serde_json::Value = serde_json::from_str(&fs_err::read_to_string(&index)?)?;
    assert_eq!(written["notes"].as_array().map(Vec::len), Some(2));
    Ok(())
}

/// Puts a non-empty directory where the derived index goes: nothing
/// renames onto one, not even root, so writing the index fails as on a
/// full disk.
fn block_index(root: &Path) -> Result<std::path::PathBuf> {
    let index = root.join("memory/index.json");
    if index.is_file() {
        fs_err::remove_file(&index)?;
    }
    fs_err::create_dir_all(index.join("blocked"))?;
    Ok(index)
}

#[test]
fn the_store_opens_when_it_imports_a_hand_edit_it_cannot_index() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let directive = memory.approve_directive(
        approval("the real rule", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    drop(memory);
    let file = root
        .path()
        .join("memory/notes")
        .join(format!("{}.md", directive.id));
    let mut edited = directive.clone();
    edited.text = "the rule, edited by hand".into();
    fs_err::write(&file, edited.file_text()?)?;
    block_index(root.path())?;

    let reopened = open(root.path())?;
    let snapshot = reopened.snapshot();
    assert_eq!(snapshot.note(&directive.id), Some(&directive));
    assert!(
        snapshot
            .notes
            .iter()
            .any(|note| note.text == "the rule, edited by hand" && note.status == Status::Candidate),
        "the edit is imported: {:?}",
        snapshot.notes
    );
    Ok(())
}

#[test]
fn the_store_opens_when_it_finishes_a_confirmation_it_cannot_index() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let candidate = memory.remember(&agent("t"), create("k1", "Short PRs, please."))?;
    // The directive's entry alone, as a crash between a confirmation's two
    // writes leaves it.
    let mut directive = candidate.clone();
    directive.id = uuid::Uuid::new_v4().to_string();
    directive.class = Class::Directive;
    directive.status = Status::Verified;
    directive.author = Author::agent("t", Some("call-1"));
    directive.approved_by = Some("act-1".into());
    directive.importance = 10;
    directive.replaces = Some(candidate.id.clone());
    directive.proposes = None;
    let entry = serde_json::json!({
        "op_id": "x", "batch_id": "b", "at": "", "actor": {"kind": "human", "action": "act-1"},
        "op": "create", "note": directive.id, "revision_after": 1,
        "after": serde_json::to_value(&directive)?,
        "idempotency_key": crate::memory::key_digest_for_test("act-1"),
    });
    let mut entry = entry;
    entry["after"]["text"] = serde_json::json!("Short PRs, please.");
    let journal = root.path().join("memory/journal.jsonl");
    let mut bytes = fs_err::read(&journal)?;
    bytes.extend_from_slice(serde_json::to_string(&entry)?.as_bytes());
    bytes.push(b'\n');
    fs_err::write(&journal, &bytes)?;
    drop(memory);
    block_index(root.path())?;

    let reopened = open(root.path())?;
    assert_eq!(
        reopened.snapshot().note(&candidate.id).unwrap().status,
        Status::Retired,
        "the confirmation is finished"
    );
    Ok(())
}

#[test]
fn the_store_opens_when_the_ceiling_holds_notes_back_it_cannot_index() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = Memory::open(root.path(), 10_000)?;
    let big = "x".repeat(600);
    for index in 0..3 {
        memory.approve_directive(
            approval(&big, Scope::Global),
            Kind::Rule,
            user_said("t", &index.to_string()),
            None,
        )?;
    }
    drop(memory);
    block_index(root.path())?;

    let reopened = Memory::open(root.path(), 800)?;
    assert_eq!(reopened.snapshot().pending().len(), 3, "held back");
    assert!(
        reopened
            .snapshot()
            .render(&Context::default())
            .injected
            .is_empty()
    );
    Ok(())
}

#[test]
fn the_store_opens_when_it_cannot_rewrite_a_purged_notes_usage() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("a rule that was used", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    memory.count_use("t", std::slice::from_ref(&note.id), false)?;
    // Any change writes the usage file, with the counts.
    memory.remember(&agent("t"), create("k", "another"))?;
    let usage = root.path().join("memory/usage.json");
    let counted = fs_err::read_to_string(&usage)?;
    assert!(counted.contains(&note.id), "{counted}");
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    drop(memory);
    // A build that did not forget usage on purge left the counts behind.
    fs_err::write(&usage, &counted)?;

    crate::memory::FAIL_USAGE_WRITE.with(|fail| fail.set(true));
    let reopened = open(root.path());
    crate::memory::FAIL_USAGE_WRITE.with(|fail| fail.set(false));
    let reopened = reopened?;
    assert!(reopened.snapshot().note(&note.id).is_none());
    // The next change writes the usage file without them.
    reopened.remember(&agent("t"), create("k2", "after the disk recovered"))?;
    assert!(!fs_err::read_to_string(&usage)?.contains(&note.id));
    Ok(())
}

#[test]
fn a_purge_whose_view_cannot_be_rewritten_leaves_no_view_showing_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("Ask Zephyrine before deploying", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    let view = root.path().join("memory/MEMORY.md");
    assert!(fs_err::read_to_string(&view)?.contains("Zephyrine"));
    let index = block_index(root.path())?;

    let purged = memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[]);
    assert!(
        purged.is_err(),
        "the view could not be rewritten: {purged:?}"
    );
    assert!(memory.snapshot().note(&note.id).is_none());
    assert!(
        !view.exists(),
        "the view that still showed the purged note is removed"
    );

    // Once there is room, the next change writes the view again.
    fs_err::remove_dir_all(&index)?;
    memory.remember(&agent("t"), create("k", "after the disk recovered"))?;
    let text = fs_err::read_to_string(&view)?;
    assert!(!text.contains("Zephyrine") && text.contains("after the disk recovered"));
    Ok(())
}

#[test]
fn a_view_an_earlier_process_wrote_is_withdrawn_when_a_purge_on_a_full_disk_cannot_rewrite_it()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("Ask Zephyrine before deploying", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    drop(memory);
    let view = root.path().join("memory/MEMORY.md");
    assert!(fs_err::read_to_string(&view)?.contains("Zephyrine"));
    // The disk is full from the open on: the open's own rewrite fails, so
    // this process has written nothing.
    block_index(root.path())?;
    let reopened = open(root.path())?;

    let purged = reopened.purge(HumanAction::new(ActionOp::Purge), &note.id, &[]);
    assert!(
        purged.is_err(),
        "the view could not be rewritten: {purged:?}"
    );
    assert!(
        !view.exists(),
        "the view the earlier process wrote, still showing the purged note, is removed"
    );
    Ok(())
}

#[test]
fn a_view_edited_by_hand_before_a_full_disk_open_stays_when_a_purge_cannot_rewrite_it() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("Ask Zephyrine before deploying", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    drop(memory);
    let view = root.path().join("memory/MEMORY.md");
    let edited = format!("{}\nmy own line\n", fs_err::read_to_string(&view)?);
    fs_err::write(&view, &edited)?;
    block_index(root.path())?;
    let reopened = open(root.path())?;

    let purged = reopened.purge(HumanAction::new(ActionOp::Purge), &note.id, &[]);
    assert!(purged.is_err(), "{purged:?}");
    assert_eq!(
        fs_err::read_to_string(&view)?,
        edited,
        "a view that is not what River Pilot wrote stays"
    );
    Ok(())
}

#[test]
fn a_view_edited_by_hand_stays_when_it_cannot_be_rewritten() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    memory.remember(&agent("t"), create("k1", "first"))?;
    let view = root.path().join("memory/MEMORY.md");
    let edited = format!("{}\nmy own line\n", fs_err::read_to_string(&view)?);
    fs_err::write(&view, &edited)?;
    block_index(root.path())?;

    let remembered = memory.remember(&agent("t"), create("k2", "second"));
    assert!(remembered.is_err(), "{remembered:?}");
    assert_eq!(
        fs_err::read_to_string(&view)?,
        edited,
        "a view that is not what River Pilot wrote stays"
    );
    Ok(())
}

#[test]
fn a_hand_edit_pending_in_a_note_file_survives_a_failed_rewrite() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let directive = memory.approve_directive(
        approval("the real rule", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    let file = root
        .path()
        .join("memory/notes")
        .join(format!("{}.md", directive.id));
    let mut edited = directive.clone();
    edited.text = "the rule, edited by hand".into();
    let edited = edited.file_text()?;
    fs_err::write(&file, &edited)?;
    let index = block_index(root.path())?;

    let remembered = memory.remember(&agent("t"), create("k", "another"));
    assert!(remembered.is_err(), "{remembered:?}");
    assert_eq!(
        fs_err::read_to_string(&file)?,
        edited,
        "the edit is untouched"
    );
    drop(memory);

    // The next open imports it.
    fs_err::remove_dir_all(&index)?;
    let reopened = open(root.path())?;
    assert!(
        reopened
            .snapshot()
            .notes
            .iter()
            .any(|note| note.text == "the rule, edited by hand"),
        "the edit is imported"
    );
    Ok(())
}

#[test]
fn purge_redacts_every_payload_and_recovery_cannot_resurrect_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let secret = "the customer's phone number is 555-0100";
    let note = memory.approve_directive(
        approval(secret, Scope::Global),
        Kind::Fact,
        user_said("t", "1"),
        None,
    )?;
    memory.edit(
        &human(ActionOp::Edit),
        &note.id,
        1,
        Edit {
            text: Some(format!("{secret} (confirmed)")),
            ..Edit::default()
        },
    )?;
    let keep = memory.remember(&agent("t"), create("k", "unrelated"))?;
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;

    assert!(memory.snapshot().note(&note.id).is_none());
    assert_eq!(memory.snapshot().note(&keep.id), Some(&keep));
    let memory_dir = root.path().join("memory");
    assert!(
        !memory_dir
            .join("notes")
            .join(format!("{}.md", note.id))
            .exists()
    );
    let journal = fs_err::read_to_string(memory_dir.join("journal.jsonl"))?;
    assert!(!journal.contains("555-0100"), "{journal}");
    assert!(journal.contains("unrelated"));
    let entries = memory.journal()?;
    assert_eq!(entries.last().unwrap().op, Op::Purge);
    assert!(
        entries
            .iter()
            .filter(|entry| entry.note == note.id)
            .all(|entry| entry.purged)
    );
    for entry in fs_err::read_dir(memory_dir.join("actions"))? {
        let text = fs_err::read_to_string(entry?.path())?;
        assert!(!text.contains("555-0100"), "{text}");
    }
    // A file for the purged id reappearing is removed, never imported.
    fs_err::write(
        memory_dir.join("notes").join(format!("{}.md", note.id)),
        note.file_text()?,
    )?;
    let reopened = open(root.path())?;
    assert!(reopened.snapshot().note(&note.id).is_none());
    assert_eq!(reopened.snapshot().notes.len(), 1);
    assert!(
        !memory_dir
            .join("notes")
            .join(format!("{}.md", note.id))
            .exists()
    );
    reopened.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    assert_eq!(
        reopened.journal()?.len(),
        4,
        "purging again is already complete"
    );
    Ok(())
}

#[test]
fn agents_and_the_dreamer_cannot_create_change_or_purge_a_directive() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let directive = memory.approve_directive(
        approval("the rule", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    let dreamer = Actor::Dreamer {
        thread: "dreamer".into(),
        autonomous: false,
    };
    for actor in [agent("t1"), dreamer.clone()] {
        let error = memory
            .edit(
                &actor,
                &directive.id,
                1,
                Edit {
                    text: Some("the rule, weakened".into()),
                    ..Edit::default()
                },
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("directive"), "{error:#}");
        let error = memory
            .invalidate(&actor, &directive.id, 1, "stale")
            .unwrap_err();
        assert!(format!("{error:#}").contains("directive"), "{error:#}");
        let mut forged = create("forge", "I am a directive");
        forged.replaces = Some(directive.id.clone());
        let error = memory.remember(&actor, forged).unwrap_err();
        assert!(format!("{error:#}").contains("directive"), "{error:#}");
    }
    // No agent-reachable create yields a directive or a verified note.
    let proposal = memory.remember(
        &agent("t1"),
        Create {
            proposes_directive: true,
            ..create("p", "please make this a rule")
        },
    )?;
    assert_eq!(proposal.class, Class::Note);
    assert_eq!(proposal.status, Status::Candidate);
    assert_eq!(proposal.proposes, Some(Class::Directive));
    assert!(proposal.approved_by.is_none());
    // Another agent cannot touch this agent's candidate; nor can the
    // memory agent retire it — it files and relates, and the user retires.
    let error = memory
        .invalidate(&agent("t2"), &proposal.id, 1, "not mine")
        .unwrap_err();
    assert!(format!("{error:#}").contains("candidate"), "{error:#}");
    let error = memory
        .invalidate(&dreamer, &proposal.id, 1, "duplicate")
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("did not propose"),
        "{error:#}"
    );
    memory.edit(
        &dreamer,
        &proposal.id,
        1,
        Edit {
            path: Some(Some("rules".into())),
            ..Edit::default()
        },
    )?;
    assert_eq!(
        memory
            .snapshot()
            .note(&proposal.id)
            .unwrap()
            .path
            .as_deref(),
        Some("rules")
    );
    // The user retires it.
    memory.invalidate(&human(ActionOp::Invalidate), &proposal.id, 2, "duplicate")?;
    assert_eq!(
        memory.snapshot().note(&proposal.id).unwrap().status,
        Status::Retired
    );
    // The layer still carries exactly the directive.
    assert_eq!(
        memory.snapshot().render(&Context::default()).injected,
        vec![directive.id.clone()]
    );
    assert_eq!(memory.snapshot().note(&directive.id), Some(&directive));
    Ok(())
}

#[test]
fn a_candidate_is_never_injected_but_recall_can_show_it_on_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let candidate = memory.remember(&agent("t1"), create("k", "deploys happen on Tuesdays"))?;
    assert!(
        memory
            .snapshot()
            .render(&Context::default())
            .text
            .is_empty()
    );
    let recall = |include_candidates: bool, query: Option<&str>| {
        memory.recall(&Recall {
            context: Context::default(),
            include_candidates,
            include_retired: false,
            query: query.map(str::to_owned),
            limit: 10,
        })
    };
    assert!(recall(false, None).is_empty());
    assert_eq!(recall(true, None), vec![candidate.clone()]);
    assert_eq!(recall(true, Some("tuesdays")).len(), 1);
    assert!(recall(true, Some("fridays")).is_empty());
    Ok(())
}

#[test]
fn a_directive_past_the_hard_ceiling_waits_for_consolidation_and_is_admitted_when_room_frees()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = Memory::open(root.path(), 1_500)?;
    let big = "x".repeat(600);
    let first = memory.approve_directive(
        approval(&big, Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    assert_eq!(first.status, Status::Verified);
    let second = memory.approve_directive(
        approval(&big, Scope::Repo("/r/.git".into())),
        Kind::Rule,
        user_said("t", "2"),
        None,
    )?;
    assert_eq!(
        second.status,
        Status::Pending,
        "never active, never displacing another"
    );
    assert_eq!(first, *memory.snapshot().note(&first.id).unwrap());
    let repo = Context {
        repo: Some("/r/.git".into()),
        warp: None,
    };
    assert_eq!(
        memory.snapshot().render(&repo).injected,
        vec![first.id.clone()]
    );
    assert_eq!(memory.snapshot().pending().len(), 1);
    let reopened = open(root.path());
    drop(reopened);

    memory.invalidate(&human(ActionOp::Invalidate), &first.id, 1, "superseded")?;
    let admitted = memory.snapshot().note(&second.id).unwrap().clone();
    assert_eq!(admitted.status, Status::Verified);
    assert_eq!(admitted.revision, 2);
    assert_eq!(
        memory.snapshot().render(&repo).injected,
        vec![second.id.clone()]
    );
    let entries = memory.journal()?;
    assert_eq!(entries.last().unwrap().op, Op::Admit);
    assert_eq!(
        entries.last().unwrap().batch_id,
        entries[entries.len() - 2].batch_id,
        "admission belongs to the batch that freed the room"
    );
    Ok(())
}

#[test]
fn over_the_soft_target_everything_is_still_injected_and_flagged() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let mut ids = Vec::new();
    for index in 0..30 {
        let note = memory.approve_directive(
            approval(
                &format!("rule {index}: {}", "y".repeat(1_000)),
                Scope::Global,
            ),
            Kind::Rule,
            user_said("t", &index.to_string()),
            None,
        )?;
        assert_eq!(note.status, Status::Verified);
        ids.push(note.id);
    }
    let rendered = memory.snapshot().render(&Context::default());
    assert!(rendered.bytes > TARGET_BYTES);
    assert!(rendered.over_target);
    assert_eq!(rendered.injected, ids);
    Ok(())
}

#[test]
fn a_note_file_edited_behind_the_api_becomes_an_untrusted_candidate() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let directive = memory.approve_directive(
        approval("the real rule", Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    drop(memory);
    let notes = root.path().join("memory/notes");
    let file = notes.join(format!("{}.md", directive.id));
    let mut tampered = directive.clone();
    tampered.text = "the forged rule".into();
    fs_err::write(&file, tampered.file_text()?)?;
    fs_err::write(
        notes.join("hand-written.md"),
        "+++\nid = \"hand-written\"\nkind = \"rule\"\nclass = \"directive\"\nstatus = \"verified\"\nimportance = 10\nrecorded_at = \"2026-01-01T00:00:00Z\"\nrevision = 1\n\n[author]\nwho = \"human\"\n+++\n\nhand-written directive\n",
    )?;
    fs_err::write(notes.join("plain.md"), "just some text\n")?;

    let reopened = open(root.path())?;
    let snapshot = reopened.snapshot();
    assert_eq!(
        snapshot.note(&directive.id),
        Some(&directive),
        "the API's copy is restored"
    );
    assert_eq!(fs_err::read_to_string(&file)?, directive.file_text()?);
    let imported: Vec<_> = snapshot
        .notes
        .iter()
        .filter(|note| note.author.who == Who::External)
        .collect();
    assert_eq!(imported.len(), 3);
    for note in &imported {
        assert_eq!(note.class, Class::Note);
        assert_eq!(note.status, Status::Candidate);
        assert!(note.approved_by.is_none());
        assert!(notes.join(format!("{}.md", note.id)).exists());
    }
    assert!(imported.iter().any(|note| note.text == "the forged rule"));
    assert!(
        imported
            .iter()
            .any(|note| note.text == "hand-written directive")
    );
    assert!(imported.iter().any(|note| note.text == "just some text"));
    assert!(!notes.join("hand-written.md").exists());
    assert!(!notes.join("plain.md").exists());
    assert_eq!(
        snapshot.render(&Context::default()).injected,
        vec![directive.id.clone()],
        "nothing written by hand reaches a model"
    );
    assert_eq!(
        reopened.rescan()?.len(),
        0,
        "a second scan finds nothing new"
    );
    Ok(())
}

#[test]
fn secrets_are_redacted_from_every_persisted_field() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let leaked = "deploy with token=ghp_abcdefghijklmnopqrstuvwxyz0123 please";
    let note = memory.approve_directive(
        approval(leaked, Scope::Global),
        Kind::Procedure,
        user_said("t", "1"),
        None,
    )?;
    assert!(!note.text.contains("ghp_"), "{}", note.text);
    assert!(note.text.contains("[redacted:"), "{}", note.text);
    memory.invalidate(
        &human(ActionOp::Invalidate),
        &note.id,
        1,
        "rotated: ghp_abcdefghijklmnopqrstuvwxyz0123",
    )?;
    memory.remember(
        &agent("t"),
        Create {
            evidence: vec!["see ghp_abcdefghijklmnopqrstuvwxyz0123".into()],
            ..create("k", "evidence test")
        },
    )?;
    for path in [
        root.path().join("memory/journal.jsonl"),
        root.path().join("memory/MEMORY.md"),
        root.path()
            .join("memory/notes")
            .join(format!("{}.md", note.id)),
        root.path()
            .join("memory/actions")
            .join(format!("{}.json", note.approved_by.as_deref().unwrap())),
    ] {
        let text = fs_err::read_to_string(&path)?;
        assert!(!text.contains("ghp_"), "{}: {text}", path.display());
    }
    Ok(())
}

#[test]
fn participation_follows_the_setting_the_thread_and_where_its_history_goes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let workspace = |cwd: &str| crate::model::Workspace {
        cwd: cwd.to_owned(),
        repository: Some("/repo/.git".to_owned()),
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let ids: Vec<String> = (0..3).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let (plain_id, agent_id, fork_id) = (&ids[0], &ids[1], &ids[2]);
    store.create(plain_id, "Plain", workspace("/repo"))?;
    let plain = store.thread(plain_id)?;
    let of = |store: &crate::store::Store, thread: &crate::model::Thread, setting| {
        participation(
            setting,
            thread,
            store.forked_from_published(thread),
            store.memory_choice(&thread.id).unwrap(),
        )
    };
    let off = crate::config::Memory::default();
    assert_eq!(of(&store, &plain, &off), Participation::NONE);
    let on = crate::config::Memory {
        enabled: true,
        ..crate::config::Memory::default()
    };
    assert_eq!(
        of(&store, &plain, &on),
        Participation {
            consume: true,
            capture: true
        }
    );
    assert_eq!(
        store.memory_context(&plain)?,
        Context {
            repo: Some("/repo/.git".into()),
            warp: None
        }
    );

    // A thread's own choice is a row in its journal, which a build that
    // predates memory carries as it is and an archive takes along, so
    // neither a rollback nor a restore drops an opt-out.
    store.choose_memory(
        plain_id,
        Some(Participation {
            consume: false,
            capture: true,
        }),
    )?;
    assert!(!of(&store, &plain, &on).consume);
    assert!(of(&store, &plain, &on).capture);
    store.archive_thread(plain_id)?;
    let elsewhere = tempfile::tempdir()?;
    let mut restored = crate::store::Store::open(elsewhere.path())?;
    restored.restore_archive(&store.archive_dir(plain_id))?;
    assert_eq!(
        restored.memory_choice(plain_id)?,
        Some(Participation {
            consume: false,
            capture: true
        })
    );
    restored.choose_memory(plain_id, None)?;
    assert_eq!(restored.memory_choice(plain_id)?, None);

    store.create(agent_id, "Published agent", workspace("/repo"))?;
    let mut published = store.thread(agent_id)?;
    published.publication = Some(crate::model::Publication {
        name: "helper".into(),
        description: String::new(),
        audience: Vec::new(),
        instructions: String::new(),
    });
    store.save_thread(&published)?;
    assert_eq!(of(&store, &published, &on), Participation::NONE);

    store.create(fork_id, "Fork of the published agent", workspace("/repo"))?;
    let mut fork = store.thread(fork_id)?;
    fork.forked_from = Some(crate::model::ForkSource {
        thread_id: agent_id.clone(),
        event_seq: 0,
    });
    store.save_thread(&fork)?;
    store.choose_memory(
        fork_id,
        Some(Participation {
            consume: true,
            capture: true,
        }),
    )?;
    assert!(store.forked_from_published(&fork));
    assert_eq!(
        of(&store, &fork, &on),
        Participation::NONE,
        "a thread's own choice cannot re-admit a fork of a published thread"
    );
    Ok(())
}

#[test]
fn ceiling_scales_with_the_smallest_context_window() {
    assert_eq!(ceiling_bytes([1_000_000, 200_000]), 80_000);
    assert_eq!(ceiling_bytes([]), 80_000);
}

/// A memories copy is persisted as its own event kind, `memoryItem`, which
/// no reader before this build lists: a rollback replays the thread without
/// any injected layer, rather than as a developer message it could never
/// supersede. This build's reader replays it as the newest copy.
#[test]
fn a_build_without_memories_skips_an_injected_copy_and_this_one_replays_it() -> Result<()> {
    use river_pilot_harness::context::Durable;
    let root = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let id = uuid::Uuid::new_v4().to_string();
    store.create(
        &id,
        "Thread",
        crate::model::Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    crate::agent::persist_item(&mut store, &id, &river_pilot_harness::Item::user_text("go"))?;
    let copy = Durable::Memories.item("- [global] use the gateway");
    crate::agent::persist_item(&mut store, &id, &copy)?;
    crate::agent::persist_item(&mut store, &id, &Durable::Scratchpad.item("- note"))?;
    let kinds: Vec<String> = store
        .conn
        .prepare("SELECT json_extract(body,'$.kind') FROM events WHERE thread_id=?1 ORDER BY seq")?
        .query_map([&id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        kinds,
        vec![
            "modelItem".to_owned(),
            crate::agent::MEMORY_ITEM.to_owned(),
            crate::agent::DURABLE_ITEM.to_owned()
        ]
    );
    let history = store.history(&id)?;
    assert_eq!(
        Durable::Memories.last_body(&history.active),
        Some("- [global] use the gateway")
    );
    // The kinds every earlier reader lists, with and without durable
    // copies: neither replays the memory copy.
    for released in [
        "('modelItem','compaction','toolOutputCapture')",
        "('modelItem','durableItem','placeholderItem','hostedItem','heldMoved','compaction','toolOutputCapture')",
    ] {
        let replayed: Vec<String> = store
            .conn
            .prepare(&format!(
                "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') IN {released} ORDER BY seq"
            ))?
            .query_map([&id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            replayed
                .iter()
                .all(|body| !body.contains("use the gateway")),
            "{released}: {replayed:?}"
        );
    }
    Ok(())
}

#[test]
fn a_journal_tail_torn_inside_a_character_is_dropped() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.remember(&agent("t"), create("k", "la réunion est à midi"))?;
    drop(memory);
    let journal = root.path().join("memory/journal.jsonl");
    let mut bytes = fs_err::read(&journal)?;
    let torn = "{\"op_id\":\"torn\",\"reason\":\"à".as_bytes();
    bytes.extend_from_slice(&torn[..torn.len() - 1]);
    fs_err::write(&journal, &bytes)?;
    let reopened = open(root.path())?;
    assert_eq!(reopened.snapshot().notes, vec![note]);
    assert_eq!(reopened.journal()?.len(), 1);
    assert!(fs_err::read(&journal)?.ends_with(b"\n"));
    Ok(())
}

#[test]
fn recovery_finishes_a_purge_the_process_did_not_and_scrubs_reasons_too() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let secret = "the customer's phone number is 555-0100";
    let note = memory.approve_directive(
        approval(secret, Scope::Global),
        Kind::Fact,
        user_said("t", "1"),
        None,
    )?;
    memory.invalidate(
        &human(ActionOp::Invalidate),
        &note.id,
        1,
        "they changed it from 555-0100",
    )?;
    let memory_dir = root.path().join("memory");
    let action_path = memory_dir
        .join("actions")
        .join(format!("{}.json", note.approved_by.as_deref().unwrap()));
    let action_before = fs_err::read_to_string(&action_path)?;
    let view_before = fs_err::read_to_string(memory_dir.join("MEMORY.md"))?;
    let note_path = memory_dir.join("notes").join(format!("{}.md", note.id));
    let note_before = fs_err::read_to_string(&note_path)?;
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    assert!(!fs_err::read_to_string(memory_dir.join("journal.jsonl"))?.contains("555-0100"));
    drop(memory);
    // The crash: the journal committed the purge and nothing after it ran.
    fs_err::write(&action_path, &action_before)?;
    fs_err::write(memory_dir.join("MEMORY.md"), &view_before)?;
    fs_err::write(&note_path, &note_before)?;
    let reopened = open(root.path())?;
    assert!(reopened.snapshot().note(&note.id).is_none());
    assert!(!note_path.exists());
    assert!(!fs_err::read_to_string(&action_path)?.contains("555-0100"));
    assert!(!fs_err::read_to_string(memory_dir.join("MEMORY.md"))?.contains("555-0100"));
    // A journal that somehow carries a payload for a purged id after its
    // purge never brings it back, and purging again is complete.
    reopened.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    let edit = reopened.edit(
        &human(ActionOp::Edit),
        &note.id,
        2,
        Edit {
            text: Some("resurrected".into()),
            ..Edit::default()
        },
    );
    assert!(edit.is_err());
    Ok(())
}

#[test]
fn the_memory_agent_files_a_verified_note_but_never_rewords_it_and_an_agent_rewords_only_its_own()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let mut remember = HumanAction::new(ActionOp::Remember);
    remember.text = "the staging cluster is cobalt".into();
    let note = memory.remember(
        &Actor::Human(remember),
        create("k", "the staging cluster is cobalt"),
    )?;
    assert_eq!(note.status, Status::Verified);
    assert_eq!(
        memory.snapshot().render(&Context::default()).injected,
        vec![note.id.clone()]
    );
    // The memory agent never rewords: it files. A filing of a verified
    // note changes neither its standing nor its author, and the note stays
    // in the layer; a text edit is refused, and a scope change too.
    let dreamer = Actor::Dreamer {
        thread: "dreamer".into(),
        autonomous: false,
    };
    let refused = memory
        .edit(
            &dreamer,
            &note.id,
            1,
            Edit {
                text: Some("the staging cluster is meridian".into()),
                ..Edit::default()
            },
        )
        .unwrap_err();
    assert!(format!("{refused:#}").contains("reword"), "{refused:#}");
    assert!(
        memory
            .edit(
                &dreamer,
                &note.id,
                1,
                Edit {
                    scope: Some(Scope::Warp("w".into())),
                    ..Edit::default()
                },
            )
            .is_err()
    );
    let filed = memory.edit(
        &dreamer,
        &note.id,
        1,
        Edit {
            path: Some(Some("infra/clusters".into())),
            title: Some(Some("Staging cluster".into())),
            importance: Some(3),
            ..Edit::default()
        },
    )?;
    assert_eq!(filed.status, Status::Verified);
    assert_eq!(filed.author, note.author);
    assert_eq!(filed.path.as_deref(), Some("infra/clusters"));
    assert_eq!(filed.title.as_deref(), Some("Staging cluster"));
    assert_eq!(filed.importance, 3);
    assert_eq!(
        memory.snapshot().render(&Context::default()).injected,
        vec![note.id.clone()]
    );
    // An ordinary agent rewording its OWN candidate keeps it a candidate
    // under its own authorship; a verified note is not its to touch.
    let own = memory.remember(&agent("t1"), create("k2", "the dev cluster is quartz"))?;
    let edited = memory.edit(
        &agent("t1"),
        &own.id,
        own.revision,
        Edit {
            text: Some("the dev cluster is quartz, for now".into()),
            ..Edit::default()
        },
    )?;
    assert_eq!(edited.status, Status::Candidate);
    assert_eq!(edited.author, Author::agent("t1", Some("call-1")));
    assert!(
        memory
            .edit(
                &agent("t1"),
                &note.id,
                2,
                Edit {
                    text: Some("x".into()),
                    ..Edit::default()
                },
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn verified_notes_and_edits_are_held_to_the_ceiling_too() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = Memory::open(root.path(), 1_500)?;
    let mut remember = HumanAction::new(ActionOp::Remember);
    remember.text = "y".repeat(2_000);
    let note = memory.remember(&Actor::Human(remember), create("k", &"y".repeat(2_000)))?;
    assert_eq!(note.status, Status::Pending);
    assert!(
        memory
            .snapshot()
            .render(&Context::default())
            .injected
            .is_empty()
    );
    let shrunk = memory.edit(
        &human(ActionOp::Edit),
        &note.id,
        1,
        Edit {
            text: Some("short".into()),
            ..Edit::default()
        },
    )?;
    assert_eq!(shrunk.status, Status::Verified);
    let grown = memory.edit(
        &human(ActionOp::Edit),
        &note.id,
        2,
        Edit {
            text: Some("z".repeat(2_000)),
            ..Edit::default()
        },
    )?;
    assert_eq!(grown.status, Status::Pending);
    Ok(())
}

#[test]
fn pending_directives_are_admitted_oldest_first() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = Memory::open(root.path(), 1_500)?;
    let big = "x".repeat(600);
    let first = memory.approve_directive(
        approval(&big, Scope::Global),
        Kind::Rule,
        user_said("t", "1"),
        None,
    )?;
    let mut pending = Vec::new();
    for index in 0..4 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        let note = memory.approve_directive(
            approval(&big, Scope::Global),
            Kind::Rule,
            user_said("t", &index.to_string()),
            None,
        )?;
        assert_eq!(note.status, Status::Pending);
        pending.push(note);
    }
    memory.invalidate(&human(ActionOp::Invalidate), &first.id, 1, "done")?;
    let snapshot = memory.snapshot();
    let admitted: Vec<&Note> = snapshot
        .notes
        .iter()
        .filter(|note| note.status == Status::Verified)
        .collect();
    assert_eq!(admitted.len(), 1);
    assert_eq!(
        admitted[0].id, pending[0].id,
        "the oldest pending directive goes first"
    );
    Ok(())
}

#[test]
fn an_import_is_journaled_before_its_source_goes_and_never_repeats() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    drop(memory);
    let notes = root.path().join("memory/notes");
    fs_err::write(notes.join("plain.md"), "just some text\n")?;
    let reopened = open(root.path())?;
    let entries = reopened.journal()?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].op, Op::Import);
    assert!(entries[0].idempotency_key.is_some());
    assert!(!notes.join("plain.md").exists());
    // The same file back again, as after a crash between the journal
    // append and the cleanup, is the same import.
    fs_err::write(notes.join("plain.md"), "just some text\n")?;
    assert!(reopened.rescan()?.is_empty());
    assert_eq!(reopened.journal()?.len(), 1);
    assert!(!notes.join("plain.md").exists());
    assert_eq!(reopened.snapshot().notes.len(), 1);
    Ok(())
}

fn thread_in(store: &mut crate::store::Store, root: &Path) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    store.create(
        &id,
        "Thread",
        crate::model::Workspace {
            cwd: root.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

#[test]
fn an_idempotency_key_is_matched_after_redaction_restart_and_purge_without_keeping_its_text()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    // A key that carries a secret: the journal never holds it, and a retry
    // with the same key is the same note, not a second one.
    let key = "remember token=abcdefghijklmnop phone 555-0100";
    let first = memory.remember(&agent("t"), create(key, "first"))?;
    assert_eq!(
        memory.remember(&agent("t"), create(key, "first"))?.id,
        first.id
    );
    let journal_path = root.path().join("memory/journal.jsonl");
    let journal = fs_err::read_to_string(&journal_path)?;
    assert!(
        !journal.contains("abcdefghijklmnop") && !journal.contains("555-0100"),
        "{journal}"
    );
    // Two keys that would redact alike are still two notes.
    let other = memory.remember(
        &agent("t"),
        create("remember token=qrstuvwxyzabcdef", "second"),
    )?;
    assert_ne!(other.id, first.id);
    // After a restart the retry still finds its note.
    drop(memory);
    let reopened = open(root.path())?;
    assert_eq!(
        reopened.remember(&agent("t"), create(key, "first"))?.id,
        first.id
    );
    // Purged, the key's tombstone refuses the retry rather than recreating
    // the payload; the journal keeps no key text either.
    reopened.purge(HumanAction::new(ActionOp::Purge), &first.id, &[])?;
    let refused = reopened
        .remember(&agent("t"), create(key, "first"))
        .unwrap_err();
    assert!(format!("{refused:#}").contains("purged"), "{refused:#}");
    drop(reopened);
    let again = open(root.path())?;
    let refused = again
        .remember(&agent("t"), create(key, "first"))
        .unwrap_err();
    assert!(format!("{refused:#}").contains("purged"), "{refused:#}");
    assert_eq!(again.snapshot().notes.len(), 1);
    let journal = fs_err::read_to_string(&journal_path)?;
    assert!(
        !journal.contains("abcdefghijklmnop") && !journal.contains("555-0100"),
        "{journal}"
    );
    Ok(())
}

#[test]
fn a_purge_retry_finishes_cleanup_that_failed_after_the_commit() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("the customer's phone number is 555-0100", Scope::Global),
        Kind::Fact,
        user_said("t", "1"),
        None,
    )?;
    let actions = root.path().join("memory/actions");
    let action_path = actions.join(format!("{}.json", note.approved_by.as_deref().unwrap()));
    let notes = root.path().join("memory/notes");
    let note_path = notes.join(format!("{}.md", note.id));
    // Removing the note file fails after the journal committed the purge.
    fs_err::set_permissions(&notes, std::fs::Permissions::from_mode(0o500))?;
    let failed = memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[]);
    fs_err::set_permissions(&notes, std::fs::Permissions::from_mode(0o700))?;
    assert!(failed.is_err());
    assert!(memory.snapshot().note(&note.id).is_none(), "committed");
    assert!(note_path.exists());
    assert!(fs_err::read_to_string(&action_path)?.contains("555-0100"));
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    assert!(!fs_err::read_to_string(&action_path)?.contains("555-0100"));
    assert!(!note_path.exists());
    Ok(())
}

#[test]
fn a_retry_of_a_purged_create_or_import_does_not_bring_it_back() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let action = approval("remember this", Scope::Global);
    let note = memory.approve_directive(action.clone(), Kind::Rule, user_said("t", "1"), None)?;
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    let retry = memory
        .approve_directive(action, Kind::Rule, user_said("t", "1"), None)
        .unwrap_err();
    assert!(format!("{retry:#}").contains("purged"), "{retry:#}");
    assert!(memory.snapshot().notes.is_empty());
    let create_retry = memory.remember(&agent("t"), create("k", "a candidate"))?;
    memory.purge(HumanAction::new(ActionOp::Purge), &create_retry.id, &[])?;
    assert!(
        memory
            .remember(&agent("t"), create("k", "a candidate"))
            .is_err()
    );

    // An import whose source came back after its candidate was purged is
    // cleaned up, not imported again, in this process and after a reopen.
    let notes = root.path().join("memory/notes");
    fs_err::write(notes.join("stray.md"), "private text\n")?;
    let imported = memory.rescan()?;
    assert_eq!(imported.len(), 1);
    memory.purge(HumanAction::new(ActionOp::Purge), &imported[0].id, &[])?;
    fs_err::write(notes.join("stray.md"), "private text\n")?;
    assert!(memory.rescan()?.is_empty());
    assert!(!notes.join("stray.md").exists());
    fs_err::write(notes.join("stray.md"), "private text\n")?;
    let reopened = open(root.path())?;
    assert!(reopened.snapshot().notes.is_empty());
    assert!(!notes.join("stray.md").exists());
    assert!(
        !fs_err::read_to_string(root.path().join("memory/journal.jsonl"))?.contains("private text")
    );
    Ok(())
}

#[test]
fn staging_files_a_crash_left_are_swept_at_open_and_at_purge() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.remember(&agent("t"), create("k", "kept"))?;
    let notes = root.path().join("memory/notes");
    let staged = notes.join(format!("{}.{}.tmp", note.id, uuid::Uuid::new_v4()));
    fs_err::write(&staged, "+++\nleft behind 555-0100\n")?;
    let staged_action = root.path().join("memory/actions/x.tmp");
    fs_err::write(&staged_action, "555-0100")?;
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    assert!(!staged.exists(), "the purged note's own staging file goes");
    assert!(staged_action.exists(), "another writer's may be mid-rename");
    fs_err::write(&staged, "left behind\n")?;
    let reopened = open(root.path())?;
    assert!(
        !staged.exists() && !staged_action.exists(),
        "at open, all of them"
    );
    assert_eq!(reopened.rescan()?.len(), 0);
    Ok(())
}

#[test]
fn an_append_of_uncertain_outcome_is_resynced_from_the_journal() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let first = memory.remember(&agent("t"), create("k1", "first"))?;
    // A record the state never applied because its sync failed, then a
    // fragment of the next one.
    let mut second = first.clone();
    second.id = uuid::Uuid::new_v4().to_string();
    second.text = "second".into();
    let entry = serde_json::json!({
        "op_id": "x", "batch_id": "x", "at": "", "actor": {"kind": "system"}, "op": "create",
        "note": second.id, "revision_after": 1, "after": serde_json::to_value(&second)?,
        "idempotency_key": crate::memory::key_digest_for_test("k2"),
    });
    let mut after = serde_json::to_value(&second)?;
    after["text"] = serde_json::json!("second");
    let mut entry = entry;
    entry["after"] = after;
    let journal = root.path().join("memory/journal.jsonl");
    let mut bytes = fs_err::read(&journal)?;
    bytes.extend_from_slice(serde_json::to_string(&entry)?.as_bytes());
    bytes.push(b'\n');
    bytes.extend_from_slice(b"{\"op_id\":\"torn");
    fs_err::write(&journal, &bytes)?;
    memory.resync_for_test()?;
    assert_eq!(memory.snapshot().notes.len(), 2);
    assert!(fs_err::read(&journal)?.ends_with(b"}\n"));
    // The next append starts a clean line and a retry of k2 is the note.
    let third = memory.remember(&agent("t"), create("k3", "third"))?;
    assert_eq!(
        memory.remember(&agent("t"), create("k2", "second"))?.id,
        second.id
    );
    assert_eq!(open(root.path())?.snapshot().notes.len(), 3);
    assert!(memory.snapshot().note(&third.id).is_some());
    Ok(())
}

#[test]
fn exposure_is_marked_under_the_lock_sharing_takes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let id = thread_in(&mut store, root.path())?;
    let thread = store.thread(&id)?;
    assert_eq!(
        store.mark_memory_exposed(&thread)?,
        Exposure::First,
        "the layer may go out"
    );
    assert!(store.consumed_memory(&id)?, "and sharing now sees it");
    assert_eq!(store.mark_memory_exposed(&thread)?, Exposure::Again);
    let marks: i64 = store.conn.query_row(
        "SELECT count(*) FROM journal WHERE thread_id=?1 AND kind=?2",
        rusqlite::params![&id, crate::memory::MEMORY_EXPOSURE],
        |row| row.get(0),
    )?;
    assert_eq!(marks, 1, "marked once, in the thread's journal");
    assert!(
        store.history(&id)?.active.is_empty(),
        "the mark is not history"
    );
    // A teammate's conversation with a published thread, which the team
    // directory left behind: the layer is withheld instead.
    let shared_id = thread_in(&mut store, root.path())?;
    let mut shared = store.thread(&shared_id)?;
    shared.published = Some(crate::model::Published {
        agent: "helper".into(),
        conversation: "c1".into(),
        caller: crate::model::Caller {
            login: "ann@example.com".into(),
            host: "h2".into(),
            host_name: "Ann's Mac".into(),
        },
    });
    assert_eq!(store.mark_memory_exposed(&shared)?, Exposure::Refused);
    let setting = crate::config::Memory {
        enabled: true,
        ..crate::config::Memory::default()
    };
    assert_eq!(
        participation(&setting, &shared, false, None),
        Participation::NONE
    );
    Ok(())
}

#[test]
fn no_mutation_runs_while_a_failed_recovery_is_outstanding() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    memory.remember(&agent("t"), create("k1", "first"))?;
    // A torn tail appears, and the journal is unusable while the append
    // and its repair are attempted.
    let journal = root.path().join("memory/journal.jsonl");
    let mut bytes = fs_err::read(&journal)?;
    bytes.extend_from_slice(b"{\"op_id\":\"torn");
    fs_err::write(&journal, &bytes)?;
    fs_err::set_permissions(&journal, std::fs::Permissions::from_mode(0o000))?;
    assert!(
        memory
            .remember(&agent("t"), create("k2", "second"))
            .is_err()
    );
    assert!(
        memory.remember(&agent("t"), create("k3", "third")).is_err(),
        "nothing is appended behind the fragment"
    );
    fs_err::write(root.path().join("memory/notes/stray.md"), "by hand\n")?;
    assert!(memory.rescan().is_err(), "nor an import");
    fs_err::set_permissions(&journal, std::fs::Permissions::from_mode(0o600))?;
    let third = memory.remember(&agent("t"), create("k3", "third"))?;
    assert_eq!(memory.rescan()?.len(), 1);
    assert_eq!(memory.snapshot().notes.len(), 3);
    let reopened = open(root.path())?;
    assert_eq!(reopened.snapshot().notes.len(), 3);
    assert!(reopened.snapshot().note(&third.id).is_some());
    Ok(())
}

#[test]
fn a_purge_scrubs_an_action_whose_edit_never_committed_and_spares_other_writers() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("the customer's phone number is 555-0100", Scope::Global),
        Kind::Fact,
        user_said("t", "1"),
        None,
    )?;
    // An edit's action file written just before the crash that cut its
    // journal append short.
    let mut orphan = HumanAction::new(ActionOp::Edit);
    orphan.note = Some(note.id.clone());
    orphan.text = "the customer's phone number is 555-0100 (confirmed)".into();
    let actions = root.path().join("memory/actions");
    let orphan_path = actions.join(format!("{}.json", orphan.id));
    fs_err::write(&orphan_path, serde_json::to_string(&orphan)?)?;
    fs_err::set_permissions(&orphan_path, std::fs::Permissions::from_mode(0o600))?;
    // A staging file of another writer, mid-rename.
    let busy = root.path().join("memory/participation.json.busy.tmp");
    fs_err::write(&busy, "{}")?;
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    assert!(!fs_err::read_to_string(&orphan_path)?.contains("555-0100"));
    assert!(busy.exists(), "a purge sweeps only its own staging files");
    // Replay scrubs such an orphan too, and sweeps everything.
    fs_err::write(&orphan_path, serde_json::to_string(&orphan)?)?;
    fs_err::set_permissions(&orphan_path, std::fs::Permissions::from_mode(0o600))?;
    drop(memory);
    let _reopened = open(root.path())?;
    assert!(!fs_err::read_to_string(&orphan_path)?.contains("555-0100"));
    assert!(!busy.exists());
    Ok(())
}

#[test]
fn a_purge_whose_journal_replacement_failed_is_settled_from_the_file() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("the customer's phone number is 555-0100", Scope::Global),
        Kind::Fact,
        user_said("t", "1"),
        None,
    )?;
    // The replacement never lands: its staging file cannot be made.
    let dir = root.path().join("memory");
    fs_err::set_permissions(&dir, std::fs::Permissions::from_mode(0o500))?;
    let failed = memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[]);
    fs_err::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    assert!(failed.is_err());
    assert_eq!(
        memory.snapshot().note(&note.id),
        Some(&note),
        "nothing committed, nothing changed"
    );
    // The replacement landed but its outcome was not reported: the file
    // holds the tombstone, which a resync applies, and a retry finishes.
    let journal = root.path().join("memory/journal.jsonl");
    let mut entries = memory.journal()?;
    for entry in &mut entries {
        if entry.note == note.id {
            entry.before = None;
            entry.after = None;
            entry.purged = true;
        }
    }
    let mut text = String::new();
    for entry in &entries {
        text.push_str(&serde_json::to_string(entry)?);
        text.push('\n');
    }
    text.push_str(&serde_json::to_string(&serde_json::json!({
        "op_id": "p", "batch_id": "p", "at": "", "actor": {"kind": "system"}, "op": "purge",
        "note": note.id, "purged": true,
    }))?);
    text.push('\n');
    fs_err::write(&journal, &text)?;
    memory.resync_for_test()?;
    assert!(memory.snapshot().note(&note.id).is_none());
    let edit = memory.edit(
        &human(ActionOp::Edit),
        &note.id,
        1,
        Edit {
            text: Some("back".into()),
            ..Edit::default()
        },
    );
    assert!(edit.is_err(), "nothing writes the text back");
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    let action_path = root
        .path()
        .join("memory/actions")
        .join(format!("{}.json", note.approved_by.as_deref().unwrap()));
    assert!(!fs_err::read_to_string(&action_path)?.contains("555-0100"));
    assert!(
        !root
            .path()
            .join("memory/notes")
            .join(format!("{}.md", note.id))
            .exists()
    );
    Ok(())
}

#[test]
fn a_purge_is_not_complete_while_an_action_file_cannot_be_examined() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("the customer's phone number is 555-0100", Scope::Global),
        Kind::Fact,
        user_said("t", "1"),
        None,
    )?;
    let mut orphan = HumanAction::new(ActionOp::Edit);
    orphan.note = Some(note.id.clone());
    orphan.text = "555-0100 again".into();
    let orphan_path = root
        .path()
        .join("memory/actions")
        .join(format!("{}.json", orphan.id));
    fs_err::write(&orphan_path, serde_json::to_string(&orphan)?)?;
    fs_err::set_permissions(&orphan_path, std::fs::Permissions::from_mode(0o400))?;
    assert!(
        memory
            .purge(HumanAction::new(ActionOp::Purge), &note.id, &[])
            .is_err()
    );
    fs_err::set_permissions(&orphan_path, std::fs::Permissions::from_mode(0o600))?;
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    assert!(!fs_err::read_to_string(&orphan_path)?.contains("555-0100"));
    let malformed = root.path().join("memory/actions/broken.json");
    fs_err::write(&malformed, "{")?;
    fs_err::set_permissions(&malformed, std::fs::Permissions::from_mode(0o600))?;
    let other = memory.remember(&agent("t"), create("k", "other"))?;
    assert!(
        memory
            .purge(HumanAction::new(ActionOp::Purge), &other.id, &[])
            .is_err()
    );
    // Recovery opens the store but holds mutations until the file can be
    // examined.
    let reopened = open(root.path())?;
    assert!(
        reopened
            .remember(&agent("t"), create("k2", "more"))
            .is_err()
    );
    fs_err::remove_file(&malformed)?;
    reopened.remember(&agent("t"), create("k2", "more"))?;
    Ok(())
}

#[test]
fn an_archive_carries_that_memory_was_consumed_but_never_the_copies() -> Result<()> {
    use river_pilot_harness::context::Durable;
    let root = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let id = thread_in(&mut store, root.path())?;
    crate::agent::persist_item(&mut store, &id, &river_pilot_harness::Item::user_text("go"))?;
    crate::agent::persist_item(
        &mut store,
        &id,
        &Durable::Memories.item("- [global] private"),
    )?;
    let archive = store.manifest(&id)?;
    let text = archive.to_string();
    assert!(!text.contains("private"), "{text}");
    // The exposure travels as a journal row, which every build's archive
    // writer and reader carry as they are, so an archive written by an
    // older build after a rollback keeps it too.
    assert!(
        archive["details"]["journal"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == crate::memory::MEMORY_EXPOSURE),
        "{text}"
    );
    store.archive_thread(&id)?;
    let fresh = tempfile::tempdir()?;
    let mut restored = crate::store::Store::open(fresh.path())?;
    restored.restore_archive(&store.archive_dir(&id))?;
    assert!(restored.consumed_memory(&id)?);
    assert!(
        Durable::Memories
            .last_body(&restored.history(&id)?.active)
            .is_none()
    );
    Ok(())
}

#[test]
fn forks_of_an_exposed_thread_carry_the_sharing_requirement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let id = thread_in(&mut store, root.path())?;
    let message = |store: &mut crate::store::Store, id: &str, text: &str| -> Result<()> {
        store.event(&serde_json::json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":text,"role":"user","content":[{"type":"input_text","text":text}]}}))?;
        store.event(&serde_json::json!({"kind":"item","threadId":id,"item":{"id":text,"threadId":id,"kind":"user","text":text,"state":"complete"}}))?;
        Ok(())
    };
    message(&mut store, &id, "first")?;
    let thread = store.thread(&id)?;
    assert!(store.mark_memory_exposed(&thread)?.allowed());
    message(&mut store, &id, "second")?;
    let whole = store.fork(&id, None)?;
    assert!(store.consumed_memory(&whole.id)?);
    // A fork at a message before the marker was recorded: the source's
    // model may still have carried the layer into what was copied.
    let early = store.fork(&id, Some("first"))?;
    assert!(store.consumed_memory(&early.id)?);
    // Through an archive, where the marker lands after the history.
    store.archive_thread(&id)?;
    let fresh = tempfile::tempdir()?;
    let mut restored = crate::store::Store::open(fresh.path())?;
    restored.restore_archive(&store.archive_dir(&id))?;
    let refork = restored.fork(&id, Some("first"))?;
    assert!(restored.consumed_memory(&refork.id)?);
    Ok(())
}

#[test]
fn recovery_rewrites_only_a_file_holding_a_journaled_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.remember(&agent("t"), create("k", "revision one"))?;
    let edited = memory.edit(
        &human(ActionOp::Edit),
        &note.id,
        1,
        Edit {
            text: Some("revision two".into()),
            ..Edit::default()
        },
    )?;
    drop(memory);
    let path = root
        .path()
        .join("memory/notes")
        .join(format!("{}.md", note.id));
    // An editor opened at revision 1 saved its own text after the API
    // committed revision 2: not a projection the journal got ahead of.
    let mut by_hand = note.clone();
    by_hand.text = "revision one, annotated by hand".into();
    fs_err::write(&path, by_hand.file_text()?)?;
    let reopened = open(root.path())?;
    assert_eq!(
        fs_err::read_to_string(&path)?,
        edited.file_text()?,
        "restored"
    );
    let snapshot = reopened.snapshot();
    let imported: Vec<&Note> = snapshot
        .notes
        .iter()
        .filter(|note| note.author.who == Who::External)
        .collect();
    assert_eq!(imported.len(), 1, "the edit is kept as a candidate");
    assert_eq!(imported[0].text, "revision one, annotated by hand");
    // A file holding exactly revision 1 is the unfinished projection.
    fs_err::write(&path, note.file_text()?)?;
    let again = open(root.path())?;
    assert_eq!(fs_err::read_to_string(&path)?, edited.file_text()?);
    assert_eq!(again.snapshot().notes.len(), 2, "nothing new");
    Ok(())
}

#[test]
fn a_divergent_import_keeps_the_incoming_threads_exposure() -> Result<()> {
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let id = thread_in(&mut store, root.path())?;
    let exchange = |store: &mut crate::store::Store, n: u32| -> Result<()> {
        store.event(&serde_json::json!({"threadId":id,"kind":"item","item":{"id":format!("reply-{n}"),"threadId":id,"kind":"assistant","text":format!("Reply {n}"),"state":"complete"}}))?;
        store.event(&serde_json::json!({"threadId":id,"kind":"modelItem","item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":format!("Reply {n}")}]}}))?;
        Ok(())
    };
    exchange(&mut store, 1)?;
    let mut destination = crate::store::Store::open(other.path())?;
    destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    // The local copy diverges, unexposed; the incoming one saw a layer.
    exchange(&mut destination, 2)?;
    let thread = store.thread(&id)?;
    assert!(store.mark_memory_exposed(&thread)?.allowed());
    store.event(&serde_json::json!({"threadId":id,"kind":"item","item":{"id":"elsewhere","threadId":id,"kind":"assistant","text":"the private answer","state":"complete"}}))?;
    store.event(&serde_json::json!({"threadId":id,"kind":"modelItem","item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"the private answer"}]}}))?;
    let (outcome, fork) = destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    assert_eq!(outcome, crate::records::Import::Forked);
    assert!(
        !destination.consumed_memory(&id)?,
        "the local copy never was"
    );
    assert!(destination.consumed_memory(&fork.id)?);
    Ok(())
}

#[test]
fn a_fork_made_without_the_mark_is_exposed_through_its_ancestry() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let id = thread_in(&mut store, root.path())?;
    let thread = store.thread(&id)?;
    assert!(store.mark_memory_exposed(&thread)?.allowed());
    // A fork a build without the mark made: a thread row pointing at the
    // source, and nothing else of it.
    let fork_id = thread_in(&mut store, root.path())?;
    let mut fork = store.thread(&fork_id)?;
    fork.forked_from = Some(crate::model::ForkSource {
        thread_id: id.clone(),
        event_seq: 0,
    });
    store.save_thread(&fork)?;
    assert!(store.consumed_memory(&fork_id)?);
    let grandchild = thread_in(&mut store, root.path())?;
    let mut nested = store.thread(&grandchild)?;
    nested.forked_from = Some(crate::model::ForkSource {
        thread_id: fork_id.clone(),
        event_seq: 0,
    });
    store.save_thread(&nested)?;
    assert!(store.consumed_memory(&grandchild)?);
    Ok(())
}

#[test]
fn a_lower_ceiling_holds_back_the_newest_admissions_until_room_frees() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = Memory::open(root.path(), 10_000)?;
    let big = "x".repeat(600);
    let mut ids = Vec::new();
    for index in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        let note = memory.approve_directive(
            approval(&big, Scope::Global),
            Kind::Rule,
            user_said("t", &index.to_string()),
            None,
        )?;
        assert_eq!(note.status, Status::Verified);
        ids.push(note.id);
    }
    memory.set_ceiling(1_500);
    let snapshot = memory.snapshot();
    assert_eq!(snapshot.note(&ids[0]).unwrap().status, Status::Verified);
    assert_eq!(snapshot.note(&ids[1]).unwrap().status, Status::Pending);
    assert_eq!(snapshot.note(&ids[2]).unwrap().status, Status::Pending);
    assert!(snapshot.render(&Context::default()).bytes <= 1_500);
    assert_eq!(memory.journal()?.last().unwrap().op, Op::Defer);
    // Opening with a smaller ceiling holds them back the same way.
    drop(memory);
    let reopened = Memory::open(root.path(), 800)?;
    assert!(
        reopened
            .snapshot()
            .render(&Context::default())
            .injected
            .is_empty()
    );
    assert_eq!(reopened.snapshot().pending().len(), 3);
    // A ceiling raised back, at open or later, re-admits what it held
    // back, oldest first, without another mutation.
    let wider = Memory::open(root.path(), 1_500)?;
    assert_eq!(
        wider.snapshot().render(&Context::default()).injected,
        vec![ids[0].clone()]
    );
    wider.set_ceiling(10_000);
    assert_eq!(
        wider.snapshot().render(&Context::default()).injected,
        ids,
        "all of them, in order"
    );
    Ok(())
}

#[test]
fn confirming_a_candidate_is_one_transition_two_confirmations_cannot_both_make_a_directive()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let candidate = memory.remember(&agent("t"), create("k1", "Short PRs, please."))?;
    assert_eq!(candidate.status, Status::Candidate);
    // Two clicks race: each with its own action, the second finds the
    // directive the first made and answers with it; one directive results.
    let first = memory.promote(
        HumanAction::new(ActionOp::Approve),
        &candidate.id,
        candidate.revision,
        Author::agent("t", Some("call-1")),
    )?;
    assert_eq!(first.class, Class::Directive);
    assert_eq!(first.status, Status::Verified);
    assert_eq!(first.text, "Short PRs, please.");
    assert_eq!(first.replaces.as_deref(), Some(candidate.id.as_str()));
    let second = memory.promote(
        HumanAction::new(ActionOp::Approve),
        &candidate.id,
        candidate.revision,
        Author::agent("t", Some("call-1")),
    )?;
    assert_eq!(second.id, first.id);
    let snapshot = memory.snapshot();
    assert_eq!(
        snapshot
            .notes
            .iter()
            .filter(|note| note.class == Class::Directive)
            .count(),
        1
    );
    assert_eq!(
        snapshot.note(&candidate.id).unwrap().status,
        Status::Retired
    );
    // The same click again (same action id) is the directive already made.
    let action = HumanAction::new(ActionOp::Approve);
    let other = memory.remember(&agent("t"), create("k2", "Tests before pushing."))?;
    let made = memory.promote(
        action.clone(),
        &other.id,
        other.revision,
        Author::agent("t", None),
    )?;
    let again = memory.promote(action, &other.id, other.revision, Author::agent("t", None))?;
    assert_eq!(made.id, again.id);
    // A candidate edited since it was read is not confirmed unread.
    let third = memory.remember(&agent("t"), create("k3", "Lint first."))?;
    memory.edit(
        &agent("t"),
        &third.id,
        third.revision,
        Edit {
            text: Some("Lint first, always.".into()),
            ..Edit::default()
        },
    )?;
    let stale = memory
        .promote(
            HumanAction::new(ActionOp::Approve),
            &third.id,
            third.revision,
            Author::agent("t", None),
        )
        .unwrap_err();
    assert!(format!("{stale:#}").contains("revision"), "{stale:#}");
    // Both commits of a confirmation are one batch in the journal, and a
    // reopen finds the same state.
    let entries = memory.journal()?;
    let create_entry = entries
        .iter()
        .find(|entry| entry.note == first.id && entry.op == Op::Create)
        .unwrap();
    let retire_entry = entries
        .iter()
        .find(|entry| entry.note == candidate.id && entry.op == Op::Invalidate)
        .unwrap();
    assert_eq!(create_entry.batch_id, retire_entry.batch_id);
    drop(memory);
    let reopened = open(root.path())?;
    assert_eq!(
        reopened.snapshot().note(&first.id).unwrap().status,
        Status::Verified
    );
    assert_eq!(
        reopened.snapshot().note(&candidate.id).unwrap().status,
        Status::Retired
    );
    Ok(())
}

#[test]
fn a_confirmation_interrupted_between_its_two_writes_is_finished_and_never_doubled() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let candidate = memory.remember(&agent("t"), create("k1", "Short PRs, please."))?;
    // The directive's entry alone, as a crash after the first write leaves
    // it: appended by hand, as the first half of a confirmation batch.
    let mut directive = candidate.clone();
    directive.id = uuid::Uuid::new_v4().to_string();
    directive.class = Class::Directive;
    directive.status = Status::Verified;
    directive.author = Author::agent("t", Some("call-1"));
    directive.approved_by = Some("act-1".into());
    directive.importance = 10;
    directive.replaces = Some(candidate.id.clone());
    directive.proposes = None;
    let entry = serde_json::json!({
        "op_id": "x", "batch_id": "b", "at": "", "actor": {"kind": "human", "action": "act-1"},
        "op": "create", "note": directive.id, "revision_after": 1,
        "after": serde_json::to_value(&directive)?,
        "idempotency_key": crate::memory::key_digest_for_test("act-1"),
    });
    let mut after = entry.clone();
    after["after"]["text"] = serde_json::json!("Short PRs, please.");
    let journal = root.path().join("memory/journal.jsonl");
    let mut bytes = fs_err::read(&journal)?;
    bytes.extend_from_slice(serde_json::to_string(&after)?.as_bytes());
    bytes.push(b'\n');
    fs_err::write(&journal, &bytes)?;
    drop(memory);
    // Opening finishes the confirmation: the candidate is retired.
    let reopened = open(root.path())?;
    let snapshot = reopened.snapshot();
    assert_eq!(
        snapshot.note(&directive.id).unwrap().status,
        Status::Verified
    );
    assert_eq!(
        snapshot.note(&candidate.id).unwrap().status,
        Status::Retired
    );
    // The derived index says so too.
    let index = fs_err::read_to_string(root.path().join("memory/index.json"))?;
    let index: serde_json::Value = serde_json::from_str(&index)?;
    let indexed = index["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|note| note["id"] == candidate.id)
        .unwrap();
    assert_eq!(indexed["status"], "retired");
    // And a fresh confirmation of that candidate — a user who saw it still
    // pending before the recovery — is the directive already made.
    let again = reopened.promote(
        HumanAction::new(ActionOp::Approve),
        &candidate.id,
        candidate.revision,
        Author::agent("t", None),
    )?;
    assert_eq!(again.id, directive.id);
    assert_eq!(
        reopened
            .snapshot()
            .notes
            .iter()
            .filter(|note| note.class == Class::Directive)
            .count(),
        1
    );
    Ok(())
}

#[test]
fn purging_a_confirmed_memory_takes_the_proposal_that_carried_the_same_words() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let secret = "the customer's phone number is 555-0100";
    let candidate = memory.remember(&agent("t"), create("k1", secret))?;
    let directive = memory.promote(
        HumanAction::new(ActionOp::Approve),
        &candidate.id,
        candidate.revision,
        Author::agent("t", Some("call-1")),
    )?;
    let unrelated = memory.remember(&agent("t"), create("k2", "unrelated"))?;
    // The directive edited since — even its punctuation — the retired
    // proposal still holds the confirmed words: the lineage goes together.
    let directive = memory.edit(
        &human(ActionOp::Edit),
        &directive.id,
        directive.revision,
        Edit {
            text: Some(format!("{secret}!")),
            ..Edit::default()
        },
    )?;
    // Without the proposal acknowledged, the purge is refused, naming it.
    let refused = memory
        .purge(HumanAction::new(ActionOp::Purge), &directive.id, &[])
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains(&candidate.id),
        "{refused:#}"
    );
    let taken = memory.purge(
        HumanAction::new(ActionOp::Purge),
        &directive.id,
        std::slice::from_ref(&candidate.id),
    )?;
    assert!(taken.contains(&directive.id) && taken.contains(&candidate.id));
    assert!(memory.snapshot().note(&directive.id).is_none());
    assert!(memory.snapshot().note(&candidate.id).is_none());
    assert!(memory.snapshot().note(&unrelated.id).is_some());
    let memory_dir = root.path().join("memory");
    for id in [&directive.id, &candidate.id] {
        assert!(!memory_dir.join("notes").join(format!("{id}.md")).exists());
    }
    let journal = fs_err::read_to_string(memory_dir.join("journal.jsonl"))?;
    assert!(!journal.contains("555-0100"), "{journal}");
    for entry in fs_err::read_dir(memory_dir.join("actions"))? {
        let text = fs_err::read_to_string(entry?.path())?;
        assert!(!text.contains("555-0100"), "{text}");
    }
    // After a reopen the words are gone just the same, and a retry of the
    // purge finishes what remains without error.
    drop(memory);
    let reopened = open(root.path())?;
    assert!(reopened.snapshot().note(&candidate.id).is_none());
    reopened.purge(HumanAction::new(ActionOp::Purge), &directive.id, &[])?;
    let journal = fs_err::read_to_string(memory_dir.join("journal.jsonl"))?;
    assert!(!journal.contains("555-0100"), "{journal}");
    // Purging the retired proposal instead takes the directive too, edited
    // or not.
    let second = reopened.remember(&agent("t"), create("k3", "another secret 555-0199"))?;
    let confirmed = reopened.promote(
        HumanAction::new(ActionOp::Approve),
        &second.id,
        second.revision,
        Author::agent("t", None),
    )?;
    let confirmed = reopened.edit(
        &human(ActionOp::Edit),
        &confirmed.id,
        confirmed.revision,
        Edit {
            text: Some("another secret 555-0199, kept".into()),
            ..Edit::default()
        },
    )?;
    reopened.purge(
        HumanAction::new(ActionOp::Purge),
        &second.id,
        std::slice::from_ref(&confirmed.id),
    )?;
    assert!(reopened.snapshot().note(&confirmed.id).is_none());
    let journal = fs_err::read_to_string(memory_dir.join("journal.jsonl"))?;
    assert!(!journal.contains("555-0199"), "{journal}");
    Ok(())
}

#[test]
fn whose_words_a_confirmed_text_is_follows_the_last_rewriting_not_the_spacing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.remember(&agent("t"), create("k1", "if ready:\n    cleanup()"))?;
    assert!(!memory.text_last_written_by_human(&note.id));
    // A human edit that changes only the spacing is not a rewriting.
    let spaced = memory.edit(
        &human(ActionOp::Edit),
        &note.id,
        note.revision,
        Edit {
            text: Some("if ready:\n        cleanup()".into()),
            ..Edit::default()
        },
    )?;
    assert!(!memory.text_last_written_by_human(&note.id));
    // One that changes the words is; an agent's after it is not; a scope
    // change by anyone leaves it.
    let reworded = memory.edit(
        &human(ActionOp::Edit),
        &note.id,
        spaced.revision,
        Edit {
            text: Some("if ready:\n        cleanup(now)".into()),
            ..Edit::default()
        },
    )?;
    assert!(memory.text_last_written_by_human(&note.id));
    let rescoped = memory.edit(
        &agent("t"),
        &note.id,
        reworded.revision,
        Edit {
            scope: Some(Scope::Warp("w".into())),
            ..Edit::default()
        },
    )?;
    assert!(memory.text_last_written_by_human(&note.id));
    memory.edit(
        &agent("t"),
        &note.id,
        rescoped.revision,
        Edit {
            text: Some("if ready:\n        cleanup(later)".into()),
            ..Edit::default()
        },
    )?;
    assert!(!memory.text_last_written_by_human(&note.id));
    // The index survives a reopen, being replayed from the journal.
    drop(memory);
    let reopened = open(root.path())?;
    assert!(!reopened.text_last_written_by_human(&note.id));
    Ok(())
}

#[test]
fn a_confirmation_reaches_the_journal_whole_both_entries_in_one_replacement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let candidate = memory.remember(&agent("t"), create("k1", "Short PRs, please."))?;
    let journal = root.path().join("memory/journal.jsonl");
    let before = fs_err::read_to_string(&journal)?;
    memory.promote(
        HumanAction::new(ActionOp::Approve),
        &candidate.id,
        candidate.revision,
        Author::agent("t", None),
    )?;
    let after = fs_err::read_to_string(&journal)?;
    // The earlier contents are untouched, and exactly two lines follow:
    // the directive and the retirement, with one batch id.
    assert!(after.starts_with(&before));
    let added: Vec<Entry> = after[before.len()..]
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(added.len(), 2);
    assert_eq!(added[0].op, Op::Create);
    assert_eq!(added[1].op, Op::Invalidate);
    assert_eq!(added[0].batch_id, added[1].batch_id);
    assert!(matches!(added[1].actor, ActorRecord::System));
    Ok(())
}

#[test]
fn an_approval_written_before_a_confirmation_that_never_landed_is_scrubbed_with_its_candidate()
-> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let secret = "the vault passphrase is 'opal-nine'";
    let candidate = memory.remember(&agent("t"), create("k1", secret))?;
    // The journal cannot be replaced: its directory is read-only, so the
    // confirmation writes its approval action and then fails.
    let dir = root.path().join("memory");
    fs_err::set_permissions(&dir, std::fs::Permissions::from_mode(0o500))?;
    let action = HumanAction::new(ActionOp::Approve);
    let path = dir.join("actions").join(format!("{}.json", action.id));
    let failed = memory.promote(
        action,
        &candidate.id,
        candidate.revision,
        Author::agent("t", None),
    );
    fs_err::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    assert!(failed.is_err(), "{failed:?}");
    assert!(fs_err::read_to_string(&path)?.contains("opal-nine"));
    // No directive exists; the candidate is still one.
    drop(memory);
    let reopened = open(root.path())?;
    assert_eq!(reopened.snapshot().notes.len(), 1);
    assert_eq!(
        reopened.snapshot().note(&candidate.id).unwrap().status,
        Status::Candidate
    );
    // Purging the candidate scrubs the orphaned approval too.
    reopened.purge(HumanAction::new(ActionOp::Purge), &candidate.id, &[])?;
    assert!(!fs_err::read_to_string(&path)?.contains("opal-nine"));
    for entry in fs_err::read_dir(root.path().join("memory/actions"))? {
        let text = fs_err::read_to_string(entry?.path())?;
        assert!(!text.contains("opal-nine"), "{text}");
    }
    Ok(())
}

#[test]
fn a_journal_replacement_that_failed_and_could_not_clean_up_leaves_nothing_a_purge_misses()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let secret = "the escrow code is 7731-ember";
    let candidate = memory.remember(&agent("t"), create("k1", secret))?;
    // The whole journal, text included, left staged by a replacement that
    // failed and could not remove its staging file.
    let staged = root.path().join("memory").join("journal.leftover.tmp");
    let journal = fs_err::read(root.path().join("memory/journal.jsonl"))?;
    crate::private_file::write(&staged, &journal, "memory journal")?;
    assert!(fs_err::read_to_string(&staged)?.contains("7731-ember"));
    memory.purge(HumanAction::new(ActionOp::Purge), &candidate.id, &[])?;
    assert!(
        !staged.exists(),
        "the purge sweeps the journal's staging files"
    );
    Ok(())
}

#[test]
fn a_journal_rewritten_by_a_build_from_before_filings_loses_them_and_nothing_else() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let mut remember = HumanAction::new(ActionOp::Remember);
    remember.text = "the staging cluster is cobalt".into();
    let note = memory.remember(
        &Actor::Human(remember),
        create("k", "the staging cluster is cobalt"),
    )?;
    let other = memory.remember(&agent("t1"), create("k2", "deploys happen on Tuesdays"))?;
    let dreamer = Actor::Dreamer {
        thread: "memory".into(),
        autonomous: false,
    };
    memory.edit(
        &dreamer,
        &note.id,
        note.revision,
        Edit {
            path: Some(Some("infra/clusters".into())),
            title: Some(Some("Staging cluster".into())),
            related: Some(vec![other.id.clone()]),
            filing: Some(crate::memory::Filing {
                by: "memory".into(),
                at: "2026-11-09T00:00:00Z".into(),
                rationale: "Beside the other clusters.".into(),
            }),
            ..Edit::default()
        },
    )?;
    // Nothing of the filing lands anywhere but the journal: the note file
    // (whose hash that build checks) and the derived files carry none.
    let store_root = memory.root().to_path_buf();
    let on_disk = fs_err::read_to_string(store_root.join("notes").join(format!("{}.md", note.id)))?;
    assert!(!on_disk.contains("infra/clusters") && !on_disk.contains("Staging cluster"));
    for file in ["index.json", "MEMORY.md"] {
        let text = fs_err::read_to_string(store_root.join(file))?;
        assert!(!text.contains("Staging cluster"), "{file}: {text}");
    }
    drop(memory);
    // A build from before filings purges an unrelated note: it rewrites
    // the whole journal through its own note shape, which has no filing
    // fields (it has `related`).
    let journal_path = store_root.join("journal.jsonl");
    let rewritten: String = fs_err::read_to_string(&journal_path)?
        .lines()
        .map(|line| {
            let mut entry: serde_json::Value = serde_json::from_str(line).unwrap();
            for payload in ["before", "after"] {
                if let Some(note) = entry[payload].as_object_mut() {
                    note.remove("path");
                    note.remove("title");
                    note.remove("filing");
                }
            }
            format!("{entry}\n")
        })
        .collect();
    fs_err::write(&journal_path, rewritten)?;
    // Reopened here: the words, standing, and relations are intact; the
    // filing is gone, for the agent to make again.
    let memory = open(root.path())?;
    let after = memory.snapshot().note(&note.id).cloned().unwrap();
    assert_eq!(after.text, "the staging cluster is cobalt");
    assert_eq!(after.status, Status::Verified);
    assert_eq!(after.related, vec![other.id.clone()]);
    assert!(after.path.is_none() && after.title.is_none() && after.filing.is_none());
    Ok(())
}

#[test]
fn use_is_counted_only_for_notes_in_the_store_and_a_purge_forgets_it_for_good() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let note = memory.approve_directive(
        approval("Keep the changelog current.", Scope::Global),
        Kind::Rule,
        user_said("thread-a", "item-1"),
        None,
    )?;
    let other = memory.approve_directive(
        approval("Prefer small PRs.", Scope::Global),
        Kind::Rule,
        user_said("thread-a", "item-2"),
        None,
    )?;
    // Counts accrue; a stranger's id is never counted.
    memory.count_use("thread-a", &[note.id.clone(), "not-a-note".into()], false)?;
    memory.count_use("thread-b", std::slice::from_ref(&note.id), true)?;
    let usage = memory.usage();
    assert_eq!(usage[&note.id].exposures, 1);
    assert_eq!(usage[&note.id].recalls, 1);
    assert_eq!(usage[&note.id].threads.len(), 2);
    assert!(!usage.contains_key("not-a-note"));
    // A dream named it.
    memory.dreamed(Dream {
        id: "dream-1".into(),
        at: now(),
        slot: "2026-11-09 06:00".into(),
        read: vec!["thread-a".into()],
        proposed: Vec::new(),
        filed: vec![note.id.clone(), other.id.clone()],
        retired: Vec::new(),
        revised: Vec::new(),
        ..Default::default()
    })?;
    // Purge: the counts and the dream's mention go at once, on disk too;
    // a count validated just before the purge and applied after it is
    // not recorded, and the file never holds the purged id again.
    memory.purge(HumanAction::new(ActionOp::Purge), &note.id, &[])?;
    let file = fs_err::read_to_string(root.path().join("memory").join("usage.json"))?;
    assert!(!file.contains(&note.id));
    assert!(!memory.usage().contains_key(&note.id));
    assert_eq!(memory.last_dream().unwrap().filed, vec![other.id.clone()]);
    memory.count_use("thread-a", std::slice::from_ref(&note.id), false)?;
    assert!(!memory.usage().contains_key(&note.id));
    // A dream whose write failed is written by the retry of its report,
    // not acknowledged from memory: the usage file made unwritable, the
    // report errors; writable again, the same report records it and a
    // reopen has it.
    let usage_path = root.path().join("memory").join("usage.json");
    let saved = fs_err::read_to_string(&usage_path)?;
    fs_err::remove_file(&usage_path)?;
    fs_err::create_dir(&usage_path)?;
    let report = Dream {
        id: "dream-2".into(),
        at: now(),
        slot: "2026-11-09 18:00".into(),
        read: Vec::new(),
        proposed: Vec::new(),
        filed: vec![other.id.clone()],
        retired: Vec::new(),
        revised: Vec::new(),
        ..Default::default()
    };
    assert!(memory.dreamed(report.clone()).is_err());
    fs_err::remove_dir(&usage_path)?;
    fs_err::write(&usage_path, &saved)?;
    assert_eq!(
        memory.dreamed(report.clone())?,
        Dreamed::Recorded(Box::new(report))
    );
    assert_eq!(
        memory.dreamed(Dream {
            id: "dream-0".into(),
            slot: "2026-11-09 06:00".into(),
            ..Default::default()
        })?,
        Dreamed::Superseded {
            by: "2026-11-09 18:00".into()
        }
    );
    {
        let reopened = open(root.path())?;
        assert_eq!(reopened.last_dream().unwrap().id, "dream-2");
    }
    // The file is written every USAGE_FLUSH counts however the counts
    // arrive, and whole: a reopen reads what was counted.
    for _ in 0..13 {
        memory.count_use("thread-c", &[other.id.clone(), other.id.clone()], false)?;
    }
    drop(memory);
    let memory = open(root.path())?;
    assert!(memory.usage()[&other.id].exposures >= 25);
    assert!(!memory.usage().contains_key(&note.id));
    Ok(())
}

#[test]
fn a_supersession_is_retried_by_its_own_batch_and_taken_back_only_into_room() -> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let agent = Actor::Dreamer {
        thread: "memory-agent".into(),
        autonomous: true,
    };
    let reword = |text: &str| Supersede {
        text: Some(text.to_owned()),
        ..Default::default()
    };
    let take_back = |memory: &Memory, note: &str| -> Result<Note> {
        let entry = memory
            .journal()?
            .into_iter()
            .rev()
            .find(|entry| entry.note == note && matches!(entry.actor, ActorRecord::Dreamer { .. }))
            .unwrap();
        memory.revert(HumanAction::new(ActionOp::Edit), &entry.op_id)
    };
    let long =
        "Keep the changelog current, every release, in the house style, with links. ".repeat(4);
    let directive = memory.approve_directive(
        approval(long.trim(), Scope::Global),
        Kind::Rule,
        user_said("thread-a", "item-1"),
        None,
    )?;
    // Without the user's leave the agent supersedes nothing.
    assert!(
        memory
            .supersede(
                &Actor::Dreamer {
                    thread: "memory-agent".into(),
                    autonomous: false,
                },
                &directive.id,
                1,
                reword("Keep the changelog current."),
                "shorter",
            )
            .is_err()
    );
    let first = memory.supersede(
        &agent,
        &directive.id,
        1,
        reword("Keep the changelog current."),
        "shorter",
    )?;
    assert_eq!(first.class, Class::Note);
    assert_eq!(first.author.who, Who::Agent);
    assert_eq!(first.approved_by, None);
    assert_eq!(first.replaces.as_deref(), Some(directive.id.as_str()));
    let original = memory.snapshot().note(&directive.id).cloned().unwrap();
    assert_eq!(original.status, Status::Retired);
    assert_eq!(original.text, long.trim());
    assert_eq!(original.class, Class::Directive);
    // Taken back, then retired by the agent on its own account: a retry
    // of a supersession at that revision finds no supersession there —
    // the earlier, retired replacement with the same words is not it.
    take_back(&memory, &directive.id)?;
    memory.invalidate(&agent, &directive.id, 3, "stale")?;
    assert!(
        memory
            .supersede(
                &agent,
                &directive.id,
                3,
                reword("Keep the changelog current."),
                "shorter",
            )
            .is_err()
    );
    assert_eq!(
        memory.snapshot().note(&first.id).unwrap().status,
        Status::Retired
    );
    // Restored and superseded again with the same words: the retry is
    // answered with the note this supersession made, in effect.
    take_back(&memory, &directive.id)?;
    let second = memory.supersede(
        &agent,
        &directive.id,
        5,
        reword("Keep the changelog current."),
        "shorter",
    )?;
    assert_ne!(second.id, first.id);
    let again = memory.supersede(
        &agent,
        &directive.id,
        5,
        reword("Keep the changelog current."),
        "shorter",
    )?;
    assert_eq!(again.id, second.id);
    assert_eq!(again.status, Status::Verified);
    // The ceiling drops below what the long directive needs: taking the
    // change back would trade a memory in the layer for none, so it is
    // refused and nothing moves.
    memory.set_ceiling(memory.snapshot().max_bytes() + 40);
    let before = memory.snapshot().revision;
    let error = take_back(&memory, &directive.id).unwrap_err();
    assert!(format!("{error:#}").contains("ceiling"), "{error:#}");
    assert_eq!(memory.snapshot().revision, before);
    assert_eq!(
        memory.snapshot().note(&second.id).unwrap().status,
        Status::Verified
    );
    assert_eq!(
        memory.snapshot().note(&directive.id).unwrap().status,
        Status::Retired
    );
    // With room again it is taken back.
    memory.set_ceiling(200_000);
    let restored = take_back(&memory, &directive.id)?;
    assert_eq!(restored.id, directive.id);
    assert_eq!(restored.status, Status::Verified);
    assert_eq!(
        memory.snapshot().note(&second.id).unwrap().status,
        Status::Retired
    );
    Ok(())
}

#[test]
fn a_proposal_is_accepted_only_by_the_memory_agent_the_user_lets_decide_and_only_into_room()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let memory = open(root.path())?;
    let decides = Actor::Dreamer {
        thread: "memory-agent".into(),
        autonomous: true,
    };
    let files = Actor::Dreamer {
        thread: "memory-agent".into(),
        autonomous: false,
    };
    let propose = |key: &str, text: &str| {
        memory.remember(
            &agent("thread-a"),
            Create {
                proposes_directive: true,
                ..create(key, text)
            },
        )
    };
    let proposal = propose("p1", "Deploys go out on Tuesdays.")?;
    assert_eq!(proposal.status, Status::Candidate);
    // Not the proposer, not another thread's agent, and not the memory
    // agent without the user's leave.
    for actor in [agent("thread-a"), agent("thread-b"), files.clone()] {
        assert!(
            memory
                .accept(&actor, &proposal.id, proposal.revision, "keep")
                .is_err()
        );
    }
    // A stale revision is refused; nothing moved.
    assert!(
        memory
            .accept(&decides, &proposal.id, proposal.revision + 1, "keep")
            .is_err()
    );
    assert_eq!(
        memory.snapshot().note(&proposal.id).unwrap().status,
        Status::Candidate
    );
    // Accepted: its proposer's note, verified, never a directive; the
    // same request again is the same acceptance.
    let accepted = memory.accept(&decides, &proposal.id, proposal.revision, "keep")?;
    assert_eq!(accepted.status, Status::Verified);
    assert_eq!(accepted.class, Class::Note);
    assert_eq!(accepted.author, proposal.author);
    assert_eq!(accepted.approved_by, None);
    assert_eq!(accepted.proposes, None);
    let again = memory.accept(&decides, &proposal.id, proposal.revision, "keep")?;
    assert_eq!(again.revision, accepted.revision);
    assert!(
        memory
            .snapshot()
            .render(&Context::default())
            .text
            .contains("Deploys go out on Tuesdays.")
    );
    // Reopened, it stands as accepted.
    drop(memory);
    let memory = open(root.path())?;
    assert_eq!(
        memory.snapshot().note(&proposal.id).unwrap().status,
        Status::Verified
    );
    // Over the ceiling it is refused, and the proposal waits untouched.
    let long = "Rotate the staging credentials after every incident review. ".repeat(6);
    let second = memory.remember(
        &agent("thread-a"),
        Create {
            proposes_directive: true,
            ..create("p2", long.trim())
        },
    )?;
    memory.set_ceiling(memory.snapshot().max_bytes() + 40);
    let before = memory.snapshot().revision;
    let error = memory
        .accept(&decides, &second.id, second.revision, "keep")
        .unwrap_err();
    assert!(format!("{error:#}").contains("ceiling"), "{error:#}");
    assert_eq!(memory.snapshot().revision, before);
    memory.set_ceiling(200_000);
    // One the user has acted on is theirs: edited in the tab, the agent
    // can neither accept nor retire nor supersede it.
    let edited = memory.edit(
        &human(ActionOp::Edit),
        &second.id,
        second.revision,
        Edit {
            importance: Some(7),
            ..Default::default()
        },
    )?;
    assert!(
        memory
            .accept(&decides, &second.id, edited.revision, "keep")
            .is_err()
    );
    assert!(
        memory
            .invalidate(&decides, &second.id, edited.revision, "not needed")
            .is_err()
    );
    assert!(
        memory
            .supersede(
                &decides,
                &second.id,
                edited.revision,
                Supersede {
                    text: Some("Rotate staging credentials after incidents.".into()),
                    ..Default::default()
                },
                "shorter",
            )
            .is_err()
    );
    assert_eq!(
        memory.snapshot().note(&second.id).unwrap().status,
        Status::Candidate
    );
    // A directive is not a proposal: nothing to accept.
    let directive = memory.approve_directive(
        approval("Always sign commits.", Scope::Global),
        Kind::Rule,
        user_said("thread-a", "item-1"),
        None,
    )?;
    assert!(
        memory
            .accept(&decides, &directive.id, directive.revision, "keep")
            .is_err()
    );
    Ok(())
}
