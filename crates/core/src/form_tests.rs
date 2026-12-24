//! Forms: `ask_question` with `form` posts every question on one Needs-you
//! card, answered together and delivered as one answer with an optional
//! note for the whole form.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::{
    message::Message,
    model::{Item, ItemState},
    needs_human::NeedKind,
    questions::{Answer, FOLDED_SKIP, FORM_NOTE_LABEL, fold_note, fold_note_into_input},
    store::Store,
    store_tests::create,
};

/// A synthetic form: one single choice with a recommendation, one multiple
/// choice, and one free-text question.
fn trip_form() -> Value {
    json!({
        "form": {
            "title": "Plan the team offsite",
            "context": "The offsite needs a venue, activities and a date before bookings close.",
            "blocked_on": "Fill in the offsite form.",
            "priority": "p2",
        },
        "questions": [
            {"question": "Which venue?", "options": ["Lakeside lodge", "City hotel"], "recommendation": "Lakeside lodge"},
            {"question": "Which activities?", "options": ["Hiking", "Cooking class", "Board games"], "multiple": true, "recommendations": ["Hiking", "Board games"]},
            {"question": "Any dietary needs to plan for?"},
        ],
    })
}

fn answered(selected: &[&str], text: &str) -> Answer {
    Answer {
        selected: selected.iter().map(|s| (*s).to_owned()).collect(),
        text: text.to_owned(),
        skipped: false,
        attachments: Vec::new(),
    }
}

fn skipped() -> Answer {
    Answer {
        selected: Vec::new(),
        text: String::new(),
        skipped: true,
        attachments: Vec::new(),
    }
}

/// The form's question item, as its card on Needs you holds it.
fn form_item(store: &Store, owner: &str) -> Result<Item> {
    let needs = store.needs_human(Some(owner))?;
    let [need] = needs.as_slice() else {
        anyhow::bail!("one card for the whole form: {needs:#?}");
    };
    Ok(serde_json::from_value(
        need.question.clone().context("the card carries its form")?,
    )?)
}

/// Answers for the synthetic form, in its questions' order.
fn trip_answers(item: &Item) -> Result<BTreeMap<String, Answer>> {
    let questions = &item.request.as_ref().context("questions")?.questions;
    Ok(BTreeMap::from([
        (questions[0].id.clone(), answered(&["Lakeside lodge"], "")),
        (
            questions[1].id.clone(),
            answered(&["Hiking", "Cooking class"], ""),
        ),
        (questions[2].id.clone(), skipped()),
    ]))
}

#[test]
fn a_form_posts_one_card_holding_every_question() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let posted = store.ask(&owner, trip_form())?;
    assert_eq!(posted.len(), 1, "one card: {posted:?}");

    let needs = store.needs_human(Some(&owner))?;
    assert_eq!(needs.len(), 1);
    let need = &needs[0];
    assert_eq!(need.kind, NeedKind::Decision);
    assert_eq!(need.title, "Plan the team offsite");
    assert_eq!(
        need.blocked_on.as_deref(),
        Some("Fill in the offsite form.")
    );
    assert!(need.context.as_deref().is_some_and(|c| c.contains("venue")));
    assert_eq!(
        need.priority,
        Some(crate::needs_human::DecisionPriority::P2)
    );
    // The recommendations belong to each question, not to the card.
    assert!(need.recommendations.is_empty() && need.recommendation.is_none());

    let item = form_item(&store, &owner)?;
    assert_eq!(item.state, ItemState::Pending);
    assert_eq!(item.text, "Plan the team offsite");
    let request = item.request.as_ref().context("request")?;
    assert_eq!(request.blocking, Some(true));
    let form = request.form.as_ref().context("asked as a form")?;
    assert_eq!(form.title, "Plan the team offsite");
    assert_eq!(form.note, None);
    let questions = &request.questions;
    assert_eq!(questions.len(), 3);
    assert_eq!(questions[0].recommendations, vec!["Lakeside lodge"]);
    assert!(questions[1].multiple);
    assert_eq!(questions[1].recommendations, vec!["Hiking", "Board games"]);
    assert!(questions[2].options.is_empty());
    let ids: std::collections::HashSet<_> = questions.iter().map(|q| &q.id).collect();
    assert_eq!(ids.len(), 3, "each question has its own ID");
    // The card's context is the form's; the questions do not repeat it.
    assert!(
        questions
            .iter()
            .all(|q| q.context.is_none() && q.blocked_on.is_none())
    );
    assert_eq!(posted[0]["questionId"], json!(item.id));
    Ok(())
}

#[test]
fn questions_asked_without_a_form_still_post_one_card_each() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let mut input = trip_form();
    input.as_object_mut().context("input")?.remove("form");
    let posted = store.ask(&owner, input)?;
    assert_eq!(posted.len(), 3);
    let needs = store.needs_human(Some(&owner))?;
    assert_eq!(needs.len(), 3);
    for need in &needs {
        let item: Item = serde_json::from_value(need.question.clone().context("question")?)?;
        let request = item.request.context("request")?;
        assert!(request.form.is_none());
        assert_eq!(request.questions.len(), 1);
        // A question asked on its own keeps no `form` on the wire.
        assert!(serde_json::to_value(&request)?.get("form").is_none());
    }
    Ok(())
}

#[test]
fn a_form_refuses_what_belongs_on_its_card_or_its_questions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    for field in ["blocked_on", "context", "priority", "about"] {
        let mut input = trip_form();
        let value = if field == "priority" {
            json!("p1")
        } else if field == "about" {
            json!(owner)
        } else {
            json!("Per question")
        };
        input["questions"][0][field] = value;
        let error = store.ask(&owner, input).unwrap_err().to_string();
        assert!(
            error.contains("on form, not on its questions"),
            "{field}: {error}"
        );
    }
    // A recommendation outside a question's choices is refused as for any decision.
    let mut input = trip_form();
    input["questions"][0]["recommendation"] = json!("Treehouse");
    let error = format!("{:#}", store.ask(&owner, input).unwrap_err());
    assert!(error.contains("one of its options"), "{error}");
    // A form needs a title.
    let mut input = trip_form();
    input["form"]["title"] = json!("  ");
    assert!(store.ask(&owner, input).is_err());
    assert!(store.needs_human(Some(&owner))?.is_empty());
    Ok(())
}

#[test]
fn a_forms_answers_reach_the_agent_once_with_the_note() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.ask(&owner, trip_form())?;
    let item = form_item(&store, &owner)?;
    let answers = trip_answers(&item)?;

    let (resolved, queued) = store.answer_noted(
        &owner,
        &item.id,
        answers.clone(),
        Some("  Two of us arrive a day late.  ".to_owned()),
        None,
    )?;
    assert_eq!(resolved.state, ItemState::Resolved);
    let form = resolved
        .request
        .as_ref()
        .and_then(|request| request.form.as_ref())
        .context("form")?;
    assert_eq!(form.note.as_deref(), Some("Two of us arrive a day late."));
    let queued = queued.context("one answer queued")?;
    assert!(
        queued.message.is_none(),
        "kept as text, so a rolled-back daemon still delivers the note"
    );
    assert!(
        queued
            .prompt
            .contains("asked as the form \"Plan the team offsite\"")
    );
    assert!(
        queued
            .prompt
            .contains(&format!("{FORM_NOTE_LABEL}Two of us arrive a day late."))
    );
    assert!(queued.prompt.contains("Lakeside lodge"));
    assert_eq!(
        store.pending_answers(&owner)?.len(),
        1,
        "one answer for the whole form"
    );
    // The card settles with the answer.
    assert!(store.needs_human(Some(&owner))?.is_empty());

    let (replies, model) = store.take_answers(&owner, &Default::default())?;
    assert_eq!((replies.len(), model.len()), (1, 1));
    let reply: Item = serde_json::from_value(replies[0].clone())?;
    let Some(Message::Answer {
        questions, form, ..
    }) = &reply.message
    else {
        anyhow::bail!("the reply carries its answers: {reply:?}");
    };
    assert_eq!(questions.len(), 3);
    assert_eq!(
        form.as_ref().and_then(|form| form.note.as_deref()),
        Some("Two of us arrive a day late.")
    );
    let earlier = reply.request.as_ref().context("earlier clients' copy")?;
    assert_eq!(earlier.form, form.clone());
    assert!(serde_json::to_string(&model)?.contains(FORM_NOTE_LABEL));
    Ok(())
}

#[test]
fn a_form_answered_without_a_note_is_typed_and_notes_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.ask(&owner, trip_form())?;
    let item = form_item(&store, &owner)?;
    let (_, queued) = store.answer_noted(
        &owner,
        &item.id,
        trip_answers(&item)?,
        Some(" ".into()),
        None,
    )?;
    let queued = queued.context("queued")?;
    assert!(queued.message.is_some());
    assert!(!queued.prompt.contains(FORM_NOTE_LABEL));
    Ok(())
}

#[test]
fn a_note_is_only_for_a_form_and_an_answer_is_recorded_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.ask(
        &owner,
        json!({"questions": [{"question": "Ship it?", "options": ["Yes", "No"]}]}),
    )?;
    let single = form_item(&store, &owner)?;
    let id = single.request.as_ref().context("request")?.questions[0]
        .id
        .clone();
    let error = store
        .answer_noted(
            &owner,
            &single.id,
            BTreeMap::from([(id, answered(&["Yes"], ""))]),
            Some("A note".into()),
            None,
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("Only a form takes a note"), "{error}");

    let other = create(&mut store, root.path())?;
    store.ask(&other, trip_form())?;
    let item = form_item(&store, &other)?;
    let answers = trip_answers(&item)?;
    let note = Some("Book early".to_owned());
    store.answer_noted(&other, &item.id, answers.clone(), note.clone(), None)?;
    // The same answer again is a no-op; a different note is a different answer.
    let (_, again) = store.answer_noted(&other, &item.id, answers.clone(), note, None)?;
    assert!(again.is_none());
    let error = store
        .answer_noted(&other, &item.id, answers, Some("Book late".into()), None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("already been answered"), "{error}");
    Ok(())
}

#[test]
fn a_form_asked_again_replaces_its_card_and_a_board_update_keeps_its_questions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.ask(&owner, trip_form())?;
    let first = form_item(&store, &owner)?;
    let posted = store.ask(&owner, trip_form())?;
    let second = form_item(&store, &owner)?;
    assert_ne!(first.id, second.id, "the same form again replaces its card");

    let card = posted[0]["id"].as_str().context("card id")?.to_owned();
    store.board(
        &owner,
        serde_json::from_value(json!({
            "op": "update",
            "item": card,
            "context": "Bookings close on Friday.",
        }))?,
    )?;
    let needs = store.needs_human(Some(&owner))?;
    assert_eq!(needs.len(), 1);
    assert_eq!(
        needs[0].context.as_deref(),
        Some("Bookings close on Friday.")
    );
    let updated = form_item(&store, &owner)?;
    let request = updated.request.context("request")?;
    assert_eq!(request.questions.len(), 3);
    assert_eq!(
        request.form.map(|form| form.title),
        Some("Plan the team offsite".to_owned())
    );
    // Choices for the whole card are refused: they go on its questions.
    let error = format!(
        "{:#}",
        store
            .board(
                &owner,
                serde_json::from_value(json!({
                    "op": "update",
                    "item": card,
                    "options": ["Yes", "No"],
                }))?,
            )
            .unwrap_err()
    );
    assert!(error.contains("go on its questions"), "{error}");
    Ok(())
}

/// A phone reads the card as any decision: its row names the question item,
/// which carries every question, and older rows deserialize as before.
#[test]
fn a_phone_reads_a_form_as_a_decision_with_its_question_item() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.ask(&owner, trip_form())?;
    let item = form_item(&store, &owner)?;
    let rows = crate::mobile_needs::read(&store)?;
    let row = &rows["needs"][0];
    assert_eq!(row["kind"], "decision");
    assert_eq!(row["title"], "Plan the team offsite");
    assert_eq!(row["questionId"], json!(item.id));
    assert_eq!(row["blockedOn"], "Fill in the offsite form.");
    // A request from a build before forms has no `form`.
    let earlier: crate::model::Request = serde_json::from_value(json!({
        "id": "q", "question": true, "blocking": false,
        "questions": [{"id": "q", "question": "Ship it?", "options": ["Yes"], "multiple": false}],
    }))?;
    assert!(earlier.form.is_none());
    Ok(())
}

#[test]
fn a_folded_note_joins_one_answer_and_is_never_dropped() {
    let mut answers = BTreeMap::from([
        ("a".to_owned(), skipped()),
        ("b".to_owned(), answered(&["Yes"], "Soon")),
        ("c".to_owned(), answered(&[], "Later")),
    ]);
    fold_note(&mut answers, " Call me first ");
    assert_eq!(answers["a"], skipped());
    assert_eq!(
        answers["b"].text,
        format!("Soon\n\n{FORM_NOTE_LABEL}Call me first")
    );
    assert_eq!(answers["c"].text, "Later");

    // With every question skipped, the first carries the note instead, and
    // still says it was skipped: a host takes no text on a skip.
    let mut answers = BTreeMap::from([("a".to_owned(), skipped()), ("b".to_owned(), skipped())]);
    fold_note(&mut answers, "Not this quarter");
    assert!(!answers["a"].skipped);
    assert_eq!(
        answers["a"].text,
        format!("{FOLDED_SKIP} {FORM_NOTE_LABEL}Not this quarter")
    );
    assert_eq!(answers["b"], skipped());

    // A blank note changes nothing.
    let mut answers = BTreeMap::from([("a".to_owned(), skipped())]);
    fold_note(&mut answers, "  ");
    assert_eq!(answers["a"], skipped());
}

#[test]
fn a_folded_input_has_no_note_left() -> Result<()> {
    let mut input = json!({
        "id": "q",
        "answers": {"a": {"selected": [], "text": "", "skipped": true}},
        "note": "Ask again next month",
    });
    fold_note_into_input(&mut input)?;
    assert!(input.get("note").is_none());
    let answers: BTreeMap<String, Answer> = serde_json::from_value(input["answers"].clone())?;
    assert_eq!(
        answers["a"].text,
        format!("{FOLDED_SKIP} {FORM_NOTE_LABEL}Ask again next month")
    );
    // An input without a note is left as it was.
    let mut plain = json!({"id": "q", "answers": {"a": {"selected": ["Yes"], "text": ""}}});
    let before = plain.clone();
    fold_note_into_input(&mut plain)?;
    assert_eq!(plain, before);
    Ok(())
}

/// A noted answer needs a daemon that takes notes; any other answer goes to
/// any daemon. A daemon that forwards one to an owner without notes folds
/// the note in first (`peers::forward`), so this guards only a link that
/// changed builds in between.
#[test]
fn a_noted_answer_needs_a_daemon_that_takes_notes() -> Result<()> {
    let answer = |input: Value| -> Result<crate::session::Request> {
        Ok(serde_json::from_value(json!({
            "request": "workflow",
            "threadId": "asker",
            "operation": "answer_question",
            "input": input,
        }))?)
    };
    let answers = json!({"a": {"selected": ["Yes"], "text": ""}});
    assert_eq!(
        answer(json!({"id": "q", "answers": answers, "note": "Thanks"}))?.requires(),
        Some(crate::link::ANSWER_NOTE)
    );
    assert_eq!(
        answer(json!({"id": "q", "answers": answers, "note": " "}))?.requires(),
        None
    );
    assert_eq!(
        answer(json!({"id": "q", "answers": answers}))?.requires(),
        None
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::ANSWER_NOTE));
    Ok(())
}

/// A daemon rolled back before the thread reads a noted answer has only its
/// text, which says the note: the prompt the queue rebuilds from carries it.
#[test]
fn a_noted_answer_read_as_text_still_says_the_note() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    store.ask(&owner, trip_form())?;
    let item = form_item(&store, &owner)?;
    let (_, queued) = store.answer_noted(
        &owner,
        &item.id,
        trip_answers(&item)?,
        Some("Keep the budget flat".into()),
        None,
    )?;
    let queued = queued.context("queued")?;
    assert!(queued.message.is_none());
    let prompt = crate::message::queued_prompt(&store, &queued)?;
    assert!(prompt.contains(&format!("{FORM_NOTE_LABEL}Keep the budget flat")));
    Ok(())
}

/// A thread that links a form's answer reads the note with the answers.
#[test]
fn a_linked_form_answer_quotes_its_note() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let reader = create(&mut store, root.path())?;
    store.ask(&owner, trip_form())?;
    let item = form_item(&store, &owner)?;
    store.answer_noted(
        &owner,
        &item.id,
        trip_answers(&item)?,
        Some("Only after the budget is approved".into()),
        None,
    )?;
    let quoted = crate::mentions::with_mentioned_context(
        &store,
        &reader,
        &format!("Per [the form](item:{owner}/{})", item.id),
    )?;
    assert!(quoted.contains("Lakeside lodge"), "{quoted}");
    assert!(
        quoted.contains(&format!(
            "{FORM_NOTE_LABEL}Only after the budget is approved"
        )),
        "{quoted}"
    );
    Ok(())
}

/// A form's stored declaration names a kind no build from before forms
/// knows, so such a build cannot read it to declare it again (a `board`
/// update): whatever the update gives, the form stays whole. This build
/// reads it as a decision with its questions, and refuses a single question
/// on a form.
#[test]
fn a_build_before_forms_cannot_turn_a_form_into_one_question() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let posted = store.ask(&owner, trip_form())?;
    let card = posted[0]["id"].as_str().context("card id")?.to_owned();
    let stored = crate::store::rows(
        &store.conn,
        "SELECT body FROM human_decisions WHERE id=?1",
        [&card],
    )?
    .pop()
    .context("the card's row")?;
    // Every build lists and answers the row as a decision.
    assert_eq!(stored["declaredKind"], "decision");
    let declaration = stored["declaration"].clone();
    let kind = declaration["kind"].as_str().context("kind")?;
    assert!(
        !["decision", "pr_approval", "action"].contains(&kind),
        "a kind an earlier build reads: {kind}"
    );
    assert!(declaration.get("question").is_none(), "{declaration}");
    let read: crate::needs_human::DeclaredNeed = serde_json::from_value(declaration)?;
    assert_eq!(read.kind, crate::needs_human::DeclaredKind::Decision);
    assert_eq!(read.questions.len(), 3);

    let error = format!(
        "{:#}",
        store
            .board(
                &owner,
                serde_json::from_value(json!({
                    "op": "update",
                    "item": card,
                    "question": "Which venue?",
                }))?,
            )
            .unwrap_err()
    );
    assert!(error.contains("no single question"), "{error}");
    assert_eq!(
        form_item(&store, &owner)?
            .request
            .context("request")?
            .questions
            .len(),
        3
    );
    Ok(())
}

/// A daemon forwarding a noted answer keeps the note for an owner that takes
/// notes, folds it for one that does not, and holds the call while it cannot
/// tell, so the window's outbox hands it over again.
#[test]
fn a_forwarded_note_is_kept_folded_or_held_by_what_the_owner_takes() -> Result<()> {
    let noted = || {
        json!({
            "id": "q",
            "answers": {"a": {"selected": ["Yes"], "text": ""}},
            "note": "Book early",
        })
    };
    let mut kept = noted();
    crate::questions::note_for_owner(&mut kept, Some(true), "laptop")?;
    assert_eq!(kept, noted());

    let mut folded = noted();
    crate::questions::note_for_owner(&mut folded, Some(false), "laptop")?;
    assert!(folded.get("note").is_none());
    assert_eq!(
        folded["answers"]["a"]["text"],
        format!("{FORM_NOTE_LABEL}Book early")
    );

    let mut held = noted();
    let error = crate::questions::note_for_owner(&mut held, None, "laptop")
        .unwrap_err()
        .to_string();
    assert!(error.starts_with(crate::link::LINK_ERROR), "{error}");
    assert_eq!(held, noted(), "nothing is folded while it cannot tell");

    // An answer without a note goes as it is, whatever the owner takes.
    let mut plain = json!({"id": "q", "answers": {"a": {"selected": ["Yes"], "text": ""}}});
    crate::questions::note_for_owner(&mut plain, None, "laptop")?;
    assert!(plain.get("note").is_none());
    Ok(())
}

/// A form changed by a board update into a pull request's card leaves its
/// questions behind, and is stored as that card, not as a form.
#[test]
fn a_form_turned_into_a_merge_card_keeps_no_questions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let owner = create(&mut store, root.path())?;
    let posted = store.ask(&owner, trip_form())?;
    let card = posted[0]["id"].as_str().context("card id")?.to_owned();
    let updated = store.board(
        &owner,
        serde_json::from_value(json!({
            "op": "update",
            "item": card,
            "kind": "merge",
            "url": "https://github.com/acme/app/pull/7",
        }))?,
    )?;
    let merge = updated["item"]["id"].as_str().context("merge card id")?;
    let stored = crate::store::rows(
        &store.conn,
        "SELECT body FROM human_decisions WHERE id=?1",
        [merge],
    )?
    .pop()
    .context("the merge card's row")?;
    assert_eq!(stored["declaration"]["kind"], "pr_approval");
    assert!(stored["declaration"].get("questions").is_none(), "{stored}");
    Ok(())
}
