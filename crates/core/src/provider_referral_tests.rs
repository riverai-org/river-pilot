//! A provider's invite (`crate::provider_referral`) against the first-run
//! preset's local stand-in service (`first_run_tests`): every shape the
//! service may answer, a friend's code and each reason it is refused, and
//! who may ask.

use std::collections::BTreeMap;

use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    first_run_tests::{sign_in_with, stand},
    provider_limits_tests::core_with_preset,
    provider_referral::{Bonus, Invite, ProviderReferrals, Reward, claim_in, read_all_in},
};

/// An invite as the service answers it, for a free account with two friends
/// joined.
fn held() -> Value {
    json!({
        "enabled": true,
        "url": "https://hosted.example/pilot/i/ab12-cd34",
        "code": "ab12-cd34",
        "joined": 2,
        "pending": 1,
        "cap": 5,
        "reward": {"percent": 50, "days": 30},
        "inviter_rewarded": true,
        "bonus": {"percent": 100, "expires_at": "2999-01-31T12:00:00+02:00"},
        "can_claim": true,
    })
}

#[tokio::test]
async fn a_signed_out_account_is_listed_and_nothing_is_asked() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), false).await;
    stand.service.lock().referral = Some(held());

    let read = read_all_in(&core, std::slice::from_ref(&stand.preset)).await;
    assert_eq!(
        read,
        ProviderReferrals {
            accounts: vec![stand.preset.sign_in.clone()],
            referrals: Vec::new(),
            transient: BTreeMap::new(),
        }
    );
    assert!(stand.service.lock().hits.is_empty());
}

#[tokio::test]
async fn an_invite_reads_as_the_service_answers_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let presets = std::slice::from_ref(&stand.preset);
    let account = stand.preset.sign_in.clone();
    let sign_in = core.state.sign_ins.get(&account)?.epoch();
    stand.service.lock().referral = Some(held());

    let read = read_all_in(&core, presets).await;
    let invite = Invite {
        account: account.clone(),
        name: stand.preset.name.clone(),
        sign_in,
        url: "https://hosted.example/pilot/i/ab12-cd34".into(),
        code: "ab12-cd34".into(),
        joined: 2,
        pending: 1,
        cap: 5,
        reward: Reward {
            percent: 50,
            days: 30,
        },
        inviter_rewarded: true,
        bonus: Some(Bonus {
            percent: 100,
            expires_at: "2999-01-31T10:00:00Z".into(),
        }),
        can_claim: true,
    };
    assert_eq!(read.referrals, vec![invite]);
    assert!(read.transient.is_empty());
    // As the window reads it.
    let wire = serde_json::to_value(&read)?;
    assert_eq!(wire["referrals"][0]["inviterRewarded"], true);
    assert_eq!(wire["referrals"][0]["canClaim"], true);
    assert_eq!(wire["referrals"][0]["signIn"], sign_in);
    assert_eq!(
        wire["referrals"][0]["bonus"],
        json!({"percent": 100, "expiresAt": "2999-01-31T10:00:00Z"})
    );
    assert!(wire.get("transient").is_none(), "{wire}");

    // A paid account that gets nothing itself, with no bonus and no code to enter.
    let mut paid = held();
    paid["inviter_rewarded"] = json!(false);
    paid["bonus"] = Value::Null;
    paid["can_claim"] = json!(false);
    stand.service.lock().referral = Some(paid);
    let read = read_all_in(&core, presets).await;
    assert!(!read.referrals[0].inviter_rewarded);
    assert!(!read.referrals[0].can_claim);
    assert_eq!(read.referrals[0].bonus, None);
    let wire = serde_json::to_value(&read)?;
    assert!(wire["referrals"][0].get("bonus").is_none(), "{wire}");

    // A bonus that ended, or does not read, leaves the invite without one.
    for bonus in [
        json!({"percent": 50, "expires_at": "2001-01-01T00:00:00Z"}),
        json!({"percent": 50, "expires_at": "soon"}),
        json!({"percent": 0, "expires_at": "2999-01-01T00:00:00Z"}),
        json!("fifty"),
    ] {
        let mut answer = held();
        answer["bonus"] = bonus.clone();
        stand.service.lock().referral = Some(answer);
        let read = read_all_in(&core, presets).await;
        assert_eq!(read.referrals.len(), 1, "{bonus}");
        assert_eq!(read.referrals[0].bonus, None, "{bonus}");
    }
    Ok(())
}

#[tokio::test]
async fn an_invite_that_is_off_missing_or_unreadable_shows_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let presets = std::slice::from_ref(&stand.preset);
    let nothing = ProviderReferrals {
        accounts: vec![stand.preset.sign_in.clone()],
        referrals: Vec::new(),
        transient: BTreeMap::new(),
    };

    // A service without the route answers 404.
    assert_eq!(read_all_in(&core, presets).await, nothing);

    // Off, alone or beside everything else.
    let mut off = held();
    off["enabled"] = json!(false);
    for answer in [json!({"enabled": false}), off, json!({})] {
        stand.service.lock().referral = Some(answer.clone());
        assert_eq!(read_all_in(&core, presets).await, nothing, "{answer}");
    }

    // On, but not an invite: each of these is one field wrong.
    let wrong = [
        ("url", json!("http://hosted.example/pilot/i/ab12")),
        ("url", json!("hosted.example/pilot/i/ab12")),
        ("url", json!("")),
        ("url", json!(7)),
        ("code", json!("")),
        ("code", json!("two words")),
        ("code", json!("x".repeat(65))),
        ("cap", json!(0)),
        ("cap", json!(-1)),
        ("cap", json!(5000)),
        ("joined", json!("two")),
        ("reward", Value::Null),
        ("reward", json!({"percent": 0, "days": 30})),
        ("reward", json!({"percent": 50, "days": 0})),
        ("reward", json!({"percent": "$5", "days": 30})),
    ];
    for (field, value) in wrong {
        let mut answer = held();
        answer[field] = value.clone();
        stand.service.lock().referral = Some(answer);
        assert_eq!(
            read_all_in(&core, presets).await,
            nothing,
            "{field}: {value}"
        );
    }

    // Not JSON at all, or not an object.
    for body in [json!("<html>"), json!([1, 2]), Value::Null] {
        stand.service.lock().referral_answer = Some((200, Vec::new(), body.clone()));
        assert_eq!(read_all_in(&core, presets).await, nothing, "{body}");
    }
    // A service that refuses this account outright.
    for status in [403, 404, 410] {
        stand.service.lock().referral_answer = Some((status, Vec::new(), json!({})));
        assert_eq!(read_all_in(&core, presets).await, nothing, "{status}");
    }
    Ok(())
}

#[tokio::test]
async fn a_service_that_cannot_answer_is_named_with_the_sign_in_it_failed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let presets = std::slice::from_ref(&stand.preset);
    let account = stand.preset.sign_in.clone();
    let session = core.state.sign_ins.get(&account)?;
    let sign_in = session.epoch();
    stand.service.lock().referral = Some(held());

    for status in [429, 500, 503] {
        stand.service.lock().referral_answer = Some((status, Vec::new(), json!({})));
        let read = read_all_in(&core, presets).await;
        assert!(read.referrals.is_empty(), "{status}");
        assert_eq!(
            read.transient,
            BTreeMap::from([(account.clone(), sign_in)]),
            "{status}"
        );
    }

    // Once it answers, the invite is read for the sign-in that stands now.
    stand.service.lock().referral_answer = None;
    session.sign_out().await?;
    assert!(read_all_in(&core, presets).await.referrals.is_empty());
    sign_in_with(&stand, &session).await;
    let read = read_all_in(&core, presets).await;
    assert!(read.transient.is_empty());
    assert_eq!(read.referrals[0].sign_in, session.epoch());
    assert!(session.epoch() > sign_in);
    Ok(())
}

#[tokio::test]
async fn a_friends_code_is_entered_and_each_refusal_is_told_apart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = core_with_preset(&stand, root.path(), true).await;
    let presets = std::slice::from_ref(&stand.preset);
    let account = stand.preset.sign_in.clone();
    let sign_in = core.state.sign_ins.get(&account)?.epoch();

    // Taken: the service answers the invite as it stands now.
    let mut after = held();
    after["can_claim"] = json!(false);
    after["bonus"] = json!({"percent": 50, "expires_at": "2999-01-31T00:00:00Z"});
    stand.service.lock().referral = Some(after);
    let taken = claim_in(&core, presets, &account, sign_in, "  friend-77 ").await?;
    assert_eq!(taken["referral"]["canClaim"], false, "{taken}");
    assert_eq!(taken["referral"]["bonus"]["percent"], 50, "{taken}");
    assert!(taken.get("error").is_none(), "{taken}");
    assert_eq!(
        stand.service.lock().referral_claims,
        vec![json!({"code": "friend-77"})]
    );

    // Refused, for each reason the service names.
    for reason in [
        "invalid_code",
        "not_eligible",
        "already_referred",
        "self_referral",
    ] {
        let status = if reason == "invalid_code" { 404 } else { 409 };
        stand.service.lock().referral_answer = Some((
            status,
            Vec::new(),
            json!({"error": {"code": reason, "message": "No."}}),
        ));
        assert_eq!(
            claim_in(&core, presets, &account, sign_in, "friend-77").await?,
            json!({"error": reason}),
        );
    }

    // A reason this does not know, or a service in trouble, is an error, and
    // none of the service's own words are passed on.
    for answer in [
        (
            400,
            json!({"error": {"code": "mystery", "message": "secret words"}}),
        ),
        (500, json!({"error": {"code": "invalid_code"}})),
        (404, json!("<html>")),
    ] {
        stand.service.lock().referral_answer = Some((answer.0, Vec::new(), answer.1.clone()));
        let error = claim_in(&core, presets, &account, sign_in, "friend-77")
            .await
            .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("did not take the code"), "{text}");
        assert!(!text.contains("secret"), "{text}");
    }

    // A code that could not be one never leaves this computer.
    let sent = stand.service.lock().referral_claims.len();
    for code in ["", "   ", "two words", "a/b", &"x".repeat(65)] {
        assert_eq!(
            claim_in(&core, presets, &account, sign_in, code).await?,
            json!({"error": "invalid_code"}),
            "{code:?}"
        );
    }
    assert_eq!(stand.service.lock().referral_claims.len(), sent);

    // Nor one entered for an earlier sign-in, or for an account not signed in.
    let stale = claim_in(&core, presets, &account, sign_in + 1, "friend-77")
        .await
        .unwrap_err();
    assert!(
        format!("{stale:#}").contains("signed in again"),
        "{stale:#}"
    );
    core.state.sign_ins.get(&account)?.sign_out().await?;
    let out = claim_in(&core, presets, &account, sign_in, "friend-77")
        .await
        .unwrap_err();
    assert!(format!("{out:#}").contains("not signed in"), "{out:#}");
    assert_eq!(stand.service.lock().referral_claims.len(), sent);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn only_this_computers_user_may_read_an_invite_or_enter_a_code() -> Result<()> {
    use crate::{
        action::Actor,
        session::{Request, handle},
    };
    let (_root, core) = crate::session_tests::core()?;
    let ask = |method: &str| Request::Backend {
        method: method.into(),
        params: json!({"account": "hosted", "signIn": 1, "code": "friend-77"}),
    };
    for method in ["provider_referral", "provider_referral_claim"] {
        for actor in [
            Actor::RemoteControl,
            Actor::Peer("hub".into()),
            Actor::Agent("thread".into()),
        ] {
            let refused = handle(&core, actor, ask(method)).await.unwrap_err();
            assert!(
                format!("{refused:#}").contains("Only this computer's user"),
                "{method}: {refused:#}"
            );
        }
    }
    // Nothing is configured: the user's own read answers an empty list.
    let read = Request::Backend {
        method: "provider_referral".into(),
        params: json!({}),
    };
    assert_eq!(
        handle(&core, Actor::User, read).await?,
        json!({"accounts": [], "referrals": []})
    );
    Ok(())
}

/// A window shows an invite only from a daemon that names the capability,
/// and a call for one goes to no daemon without it.
#[test]
fn reading_an_invite_needs_a_daemon_that_names_provider_referral() {
    use crate::session::Request;
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::PROVIDER_REFERRAL));
    for method in ["provider_referral", "provider_referral_claim"] {
        let request = Request::Backend {
            method: method.into(),
            params: json!({}),
        };
        assert_eq!(request.requires(), Some(crate::link::PROVIDER_REFERRAL));
    }
    let limits = Request::Backend {
        method: "provider_limits".into(),
        params: json!({}),
    };
    assert_eq!(limits.requires(), None);
}

#[test]
fn preset_validation_rejects_a_non_https_or_non_oauth_referral_url() {
    let valid = r#"
id = "example"
name = "Example"
description = "Example sign-in provider"
connect = "sign-in"
signIn = "example"
[oauth]
name = "Example"
issuer = "https://example.test"
clientId = "example"
[referral]
url = "https://example.test/v1/account/referral"
[[providers]]
id = "example"
name = "Example"
api = "responses"
baseUrl = "https://example.test/v1"
auth = "bearer"
credential = "session:example"
"#;
    let parsed = crate::provider::parse_and_merge_presets(&[("example", valid)], &[]).unwrap();
    assert_eq!(
        parsed[0].referral.as_ref().map(|r| r.url.as_str()),
        Some("https://example.test/v1/account/referral")
    );
    let refused = |text: &str| {
        format!(
            "{:#}",
            crate::provider::parse_and_merge_presets(&[("example", text)], &[]).unwrap_err()
        )
    };

    let api_key_preset = r#"
id = "example"
name = "Example"
description = "Example API-key provider"
connect = "key"
[referral]
url = "https://example.test/v1/account/referral"
[[providers]]
id = "example"
name = "Example"
api = "responses"
baseUrl = "https://example.test/v1"
auth = "bearer"
credential = "token:example"
"#;
    let err = refused(api_key_preset);
    assert!(
        err.contains("only a preset that signs in through [oauth] offers an invite"),
        "{err}"
    );

    let err = refused(&valid.replace(
        "https://example.test/v1/account",
        "http://example.test/v1/account",
    ));
    assert!(err.contains("referral.url must be https"), "{err}");
    let err = refused(&valid.replace("https://example.test/v1/account/referral", "not a url"));
    assert!(err.contains("referral.url is not a URL"), "{err}");
    let err = refused(&valid.replace(
        "url = \"https://example.test/v1/account/referral\"",
        "url = \"https://example.test/v1/account/referral\"\nextra = true",
    ));
    assert!(err.contains("extra"), "{err}");

    // The built-in first-run preset declares an https invite URL, on its own
    // service's origin.
    let first_run = crate::provider::presets()
        .iter()
        .find(|preset| preset.first_run)
        .expect("first-run preset exists");
    let referral = first_run
        .referral
        .as_ref()
        .expect("first-run preset declares [referral]");
    assert!(referral.url.starts_with("https://"));
    assert!(crate::provider::is_preset_service_url(&referral.url));
}
