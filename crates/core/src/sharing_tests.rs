//! A provider's data sharing (`crate::sharing`) against the first-run
//! preset's service (`first_run_tests`): read with the account's session,
//! shown only as the service words it, and turned on or off with the
//! version of the words shown.

use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::Arc,
};

use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    first_run_tests::{Stand, signed_in_as, stand},
    provider::Preset,
    sharing::{Offer, Shown, offers_in, set_in},
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

/// A core with its data in `root`, set up with `stand`'s providers and its
/// sign-in, signed in there.
async fn signed_in_core(stand: &Stand, root: &Path) -> Core {
    signed_in_as(stand, root, &stand.preset.sign_in).await;
    let config = Config {
        providers: stand.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            stand.preset.sign_in.clone(),
            stand.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "test".into(),
    };
    let state = Arc::new(State::new(install, Store::open(root).unwrap(), config, None).unwrap());
    Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform))
}

/// `set_in`, as the window answers the state it shows: the one held, for
/// the account's sign-in now, with `version` for the words.
async fn respond(
    core: &Core,
    presets: &[Preset],
    account: &str,
    enabled: bool,
    version: Value,
) -> Result<Value> {
    let held = core.state.sharing.get(account);
    let shown = Shown {
        sign_in: core
            .state
            .sign_ins
            .get(account)
            .map_or(0, |session| session.epoch()),
        version,
        epoch: held.as_ref().and_then(|held| held.epoch.clone()),
        subject: held.and_then(|held| held.subject),
    };
    set_in(core, presets, account, enabled, shown).await
}

/// The states the window shows, as it shows them: offered, or on.
async fn shown(core: &Core, presets: &[Preset]) -> Vec<Offer> {
    offers_in(core, presets)
        .await
        .offers
        .into_iter()
        .filter(|offer| offer.offered || offer.enabled)
        .collect()
}

fn offered(version: Value, enabled: bool) -> Value {
    json!({
        "offered": true,
        "enabled": enabled,
        "version": version,
        "revision": 0,
        "title": "  Share what you send  ",
        "disclosure": "The service's own account of what it keeps.",
        "policy_url": "https://policy.example/sharing",
    })
}

/// How many requests the service's data sharing received.
fn asked_of(stand: &Stand) -> usize {
    let service = stand.service.lock();
    let path = stand
        .preset
        .sharing
        .as_ref()
        .map(|sharing| reqwest::Url::parse(&sharing.url).unwrap().path().to_owned())
        .unwrap();
    service
        .hits
        .iter()
        .filter(|hit| hit.ends_with(&format!(" {path}")))
        .count()
}

#[tokio::test]
async fn welcome_waits_for_consent_before_probing_inference() -> Result<()> {
    use crate::providers::check_connection;

    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let presets = std::slice::from_ref(&stand.preset);
    let core = signed_in_core(&stand, root.path()).await;
    stand.service.lock().sharing = Some(offered(json!(1), false));
    // Even a check already in flight as sign-in finishes can't probe before
    // the first read. A service without a separate required flag needs consent.
    check_connection(&core).await.unwrap_err();
    assert!(shown(&core, presets).await[0].required);
    check_connection(&core).await.unwrap_err();
    assert!(stand.service.lock().inference.is_empty());
    assert!(stand.service.lock().sharing_puts.is_empty());
    assert!(core.state.notices.lock().is_empty());
    respond(&core, presets, &stand.preset.sign_in, true, json!(1)).await?;
    check_connection(&core).await?;
    assert!(!stand.service.lock().inference.is_empty());
    Ok(())
}

#[tokio::test]
async fn welcome_can_probe_when_the_offer_is_optional() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stand = stand().await;
    let core = signed_in_core(&stand, root.path()).await;
    let mut optional = offered(json!(1), false);
    optional["required"] = json!(false);
    stand.service.lock().sharing = Some(optional);
    let offers = shown(&core, &[stand.preset]).await;
    assert!(!offers[0].required);
    crate::providers::check_connection(&core).await?;
    assert!(stand.service.lock().sharing_puts.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_offer_is_the_service_s_words_and_off_until_turned_on() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    let account = stand.preset.sign_in.clone();
    stand.service.lock().sharing = Some(offered(json!(3), false));

    let offers = shown(&core, &presets).await;
    assert_eq!(offers.len(), 1, "one offer for the one account");
    let offer = &offers[0];
    assert_eq!(offer.account, account);
    assert_eq!(offer.name, stand.preset.providers[0].display_name());
    assert!(!offer.enabled, "off until the service says it is on");
    assert_eq!(offer.version, json!(3));
    assert_eq!(offer.title, "Share what you send");
    assert_eq!(
        offer.disclosure,
        "The service's own account of what it keeps."
    );
    assert_eq!(
        offer.policy_url.as_deref(),
        Some("https://policy.example/sharing")
    );
    assert!(offer.offered);
    assert_eq!(offer.revision, 0);
    assert!(!offer.asked);
    // The window reads it as the service words it.
    let window = serde_json::to_value(offer).unwrap();
    assert_eq!(window["policyUrl"], "https://policy.example/sharing");
    assert_eq!(window["version"], 3);

    // Turning it on names the version shown, and the answer, recorded,
    // raises the revision and is noted here.
    let answer = respond(&core, &presets, &account, true, json!(3))
        .await
        .unwrap();
    assert_eq!(answer["changed"], false);
    assert_eq!(answer["offer"]["enabled"], true);
    assert_eq!(answer["offer"]["revision"], 1);
    assert_eq!(answer["offer"]["asked"], true);
    // It names the state it answers, as the service gave it.
    assert_eq!(
        stand.service.lock().sharing_puts,
        [json!({
            "enabled": true,
            "version": 3,
            "epoch": offer.epoch.clone().unwrap(),
            "account": "subject-a",
        })]
    );
    assert!(shown(&core, &presets).await[0].enabled);
    assert!(shown(&core, &presets).await[0].asked);
    let noted = root.path().join("provider-sharing.json");
    assert_eq!(
        fs_err::metadata(&noted).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A service that answers a change with no body is read again.
    stand.service.lock().sharing_put_empty = true;
    let answer = respond(&core, &presets, &account, false, json!(3))
        .await
        .unwrap();
    assert_eq!(answer["changed"], false);
    assert_eq!(answer["offer"]["enabled"], false);
    assert_eq!(answer["offer"]["revision"], 2);

    // New words refuse an answer to the old ones: the refusal carries the
    // words now held, and nothing changed at the service.
    {
        let mut service = stand.service.lock();
        let held = service.sharing.as_mut().unwrap();
        held["version"] = json!("2026-12");
        held["title"] = json!("New words");
    }
    let reads = asked_of(&stand);
    let answer = respond(&core, &presets, &account, true, json!(3))
        .await
        .unwrap();
    assert_eq!(asked_of(&stand), reads + 1, "read from the refusal");
    assert_eq!(answer["changed"], true);
    assert_eq!(answer["offer"]["revision"], 2);
    assert_eq!(answer["offer"]["version"], "2026-12");
    assert_eq!(answer["offer"]["title"], "New words");
    assert_eq!(answer["offer"]["enabled"], false);
    assert_eq!(
        stand.service.lock().sharing.as_ref().unwrap()["enabled"],
        false
    );
    // Answering the words now shown turns it on.
    let answer = respond(&core, &presets, &account, true, json!("2026-12"))
        .await
        .unwrap();
    assert_eq!(answer["offer"]["enabled"], true);
    assert_eq!(answer["offer"]["revision"], 3);

    // Any other failure is an error, and changes nothing here: a server
    // error, or a refusal with no new words to show.
    stand.service.lock().sharing_answer = Some((
        503,
        Vec::new(),
        json!({"error": {"code": "unavailable", "message": "Try later.", "retryable": true}}),
    ));
    let error = respond(&core, &presets, &account, false, json!("2026-12"))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("Try later."), "{error:#}");
    stand.service.lock().sharing_answer = None;
    let held = stand.service.lock().sharing.clone().unwrap();
    stand.service.lock().sharing = Some(json!({"refuse": "every change"}));
    let error = respond(&core, &presets, &account, false, json!("2026-12"))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 409"), "{error:#}");
    stand.service.lock().sharing = Some(held);
    // An answer must name the words it answers.
    stand.service.lock().sharing_answer = None;
    let puts = stand.service.lock().sharing_puts.len();
    for version in [Value::Null, json!(""), json!(true), json!({})] {
        assert!(
            respond(&core, &presets, &account, false, version)
                .await
                .is_err()
        );
    }
    assert_eq!(stand.service.lock().sharing_puts.len(), puts);
}

/// The offer a service promotes with its sharing reaches the window as the
/// service words it, and nothing does while the service sends none, or one
/// that names no model or has no title.
#[tokio::test]
async fn a_promotion_is_the_service_s_own_and_absent_when_it_sends_none() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    let mut answer = offered(json!(1), false);
    answer["offer"] = json!({
        "title": "Free model",
        "label": "Launch offer",
        "text": "Use Kimi for free while you share.",
        "models": ["vendor/model-1"],
    });
    stand.service.lock().sharing = Some(answer.clone());
    let offer = shown(&core, &presets).await.remove(0);
    let promotion = offer.promotion.clone().expect("the service promotes one");
    assert_eq!(promotion.title, "Free model");
    assert_eq!(promotion.models, ["vendor/model-1"]);
    let window = serde_json::to_value(&offer).unwrap();
    assert_eq!(
        window["promotion"]["text"],
        json!("Use Kimi for free while you share.")
    );

    for broken in [
        json!(null),
        json!({"title": "", "label": "", "text": "", "models": ["m"]}),
        json!({"title": "Free", "label": "", "text": "", "models": []}),
    ] {
        answer["offer"] = broken;
        stand.service.lock().sharing = Some(answer.clone());
        let offer = shown(&core, &presets).await.remove(0);
        assert!(offer.promotion.is_none(), "{:?}", offer.promotion);
        assert!(
            serde_json::to_value(&offer)
                .unwrap()
                .get("promotion")
                .is_none()
        );
    }
}

#[tokio::test]
async fn nothing_is_offered_unless_the_service_offers_it_to_a_signed_in_account() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    let account = stand.preset.sign_in.clone();

    // A service without the route, one that says it offers nothing, one
    // that fails, and answers that are not an offer: all quietly none.
    let not_offers = [
        None,
        Some(json!({"offered": false, "enabled": false, "version": 1, "title": "t"})),
        Some(json!({"offered": true, "enabled": false, "title": "No version"})),
        Some(json!({"offered": true, "enabled": false, "version": 1, "title": " "})),
        Some(json!({"offered": true, "enabled": false, "version": null, "title": "t"})),
        Some(json!({"offered": "yes", "version": 1, "title": "t"})),
        Some(json!(["not", "an", "offer"])),
    ];
    for answer in not_offers {
        stand.service.lock().sharing = answer.clone();
        assert!(shown(&core, &presets).await.is_empty(), "{answer:?}");
    }
    stand.service.lock().sharing = Some(offered(json!(1), true));
    for (status, body) in [
        (500, json!({"error": {"message": "broken"}})),
        (
            403,
            json!({"error": {"code": "not_allowed", "message": "no", "retryable": false}}),
        ),
        (200, json!("not json, as the service sends it")),
    ] {
        stand.service.lock().sharing_answer = Some((status, Vec::new(), body));
        assert!(shown(&core, &presets).await.is_empty(), "{status}");
    }
    stand.service.lock().sharing_answer = None;

    // A policy link that is not https is not shown; the offer is.
    let mut plain = offered(json!(1), true);
    plain["policy_url"] = json!("http://policy.example/sharing");
    stand.service.lock().sharing = Some(plain);
    let offers = shown(&core, &presets).await;
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].policy_url, None);

    // A preset that offers no data sharing is never asked.
    let before = asked_of(&stand);
    let without: Vec<Preset> = presets
        .iter()
        .cloned()
        .map(|mut preset| {
            preset.sharing = None;
            preset
        })
        .collect();
    assert!(shown(&core, &without).await.is_empty());
    assert!(
        respond(&core, &without, &account, true, json!(1))
            .await
            .is_err()
    );
    assert_eq!(asked_of(&stand), before);

    // Nor is an account that is signed out.
    core.state
        .sign_ins
        .get(&account)
        .unwrap()
        .sign_out()
        .await
        .unwrap();
    assert!(shown(&core, &presets).await.is_empty());
    assert!(
        respond(&core, &presets, &account, true, json!(1))
            .await
            .is_err()
    );
    assert_eq!(asked_of(&stand), before);
}

#[tokio::test]
async fn the_window_asks_until_an_answer_is_recorded() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    let account = stand.preset.sign_in.clone();
    stand.service.lock().sharing = Some(offered(json!(1), false));
    // An answer given here counts, to a service that keeps no count.
    let mut uncounted = offered(json!(1), false);
    uncounted.as_object_mut().unwrap().remove("revision");
    stand.service.lock().sharing_answer = Some((200, Vec::new(), uncounted));
    assert!(!shown(&core, &presets).await[0].asked);
    respond(&core, &presets, &account, false, json!(1))
        .await
        .unwrap();
    assert!(shown(&core, &presets).await[0].asked);
    // A damaged note asks again rather than never.
    let noted = root.path().join("provider-sharing.json");
    crate::private_file::write(&noted, b"{", "test").unwrap();
    assert!(!shown(&core, &presets).await[0].asked);
    stand.service.lock().sharing_answer = None;

    // A note that cannot be written does not undo the answer the service
    // took: the window shows it, and the status bar says why.
    fs_err::remove_file(&noted).unwrap();
    fs_err::create_dir(&noted).unwrap();
    let answer = respond(&core, &presets, &account, true, json!(1))
        .await
        .unwrap();
    assert_eq!(answer["changed"], false);
    assert_eq!(answer["offer"]["enabled"], true);
    assert_eq!(
        stand.service.lock().sharing.as_ref().unwrap()["enabled"],
        true
    );

    // An answer the service recorded counts, wherever it was given, such as
    // on its sign-in page, with no note here.
    fs_err::remove_dir(&noted).unwrap();
    stand.service.lock().sharing.as_mut().unwrap()["revision"] = json!(7);
    assert!(shown(&core, &presets).await[0].asked);
}

#[tokio::test]
async fn sharing_that_is_on_can_be_turned_off_once_it_is_no_longer_offered() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    let account = stand.preset.sign_in.clone();
    // As a service no longer offering it answers: no words, but the version
    // to answer.
    stand.service.lock().sharing =
        Some(json!({"offered": false, "enabled": true, "version": 3, "revision": 4}));
    let offers = shown(&core, &presets).await;
    assert_eq!(offers.len(), 1);
    assert!(!offers[0].offered);
    assert!(offers[0].enabled);
    assert_eq!(offers[0].title, "");
    let answer = respond(&core, &presets, &account, false, json!(3))
        .await
        .unwrap();
    assert_eq!(answer["offer"]["enabled"], false);
    assert_eq!(
        answer["offer"]["offered"], false,
        "off, and offered no more"
    );
    assert_eq!(
        stand.service.lock().sharing.as_ref().unwrap()["revision"],
        5
    );
    assert!(shown(&core, &presets).await.is_empty());
    // It cannot be turned on again while it is not offered.
    assert!(
        respond(&core, &presets, &account, true, json!(3))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_session_asks_as_a_bearer_whatever_scheme_inference_uses() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    for provider in &mut core.state.config.lock().providers {
        provider.auth = river_pilot_harness::AuthScheme::ApiKey;
    }
    stand.service.lock().sharing = Some(offered(json!(1), false));
    let offers = shown(&core, &presets).await;
    assert_eq!(offers.len(), 1, "the service took the session as a Bearer");
    let answer = respond(&core, &presets, &stand.preset.sign_in, true, json!(1))
        .await
        .unwrap();
    assert_eq!(answer["offer"]["enabled"], true);
}

/// What a provider asks to have shared, and the answer, are this computer's
/// user's alone: not a phone's, a linked host's or an agent's.
#[tokio::test(flavor = "multi_thread")]
async fn only_this_computers_user_may_see_or_answer_it() -> Result<()> {
    use crate::{
        action::Actor,
        session::{Request, handle},
    };
    let (root, core) = crate::session_tests::core()?;
    let ask = |method: &str, params: Value| Request::Backend {
        method: method.into(),
        params,
    };
    let calls = [
        ("provider_sharing", json!({})),
        (
            "provider_sharing_set",
            json!({"account": "hosted", "signIn": 1, "enabled": true, "version": 1}),
        ),
    ];
    for actor in [
        Actor::RemoteControl,
        Actor::Peer("hub".into()),
        Actor::Agent("thread".into()),
    ] {
        for (method, params) in &calls {
            let refused = handle(&core, actor.clone(), ask(method, params.clone()))
                .await
                .unwrap_err();
            assert!(
                format!("{refused:#}").contains("Only this computer's user"),
                "{method}: {refused:#}"
            );
        }
    }
    assert!(!root.path().join("provider-sharing.json").exists());
    // The user sees nothing offered with no provider signed in, and may not
    // answer for an account that offers nothing.
    assert_eq!(
        handle(&core, Actor::User, ask("provider_sharing", json!({}))).await?,
        json!({"accounts": [], "offers": []})
    );
    assert!(
        handle(&core, Actor::User, ask(calls[1].0, calls[1].1.clone()))
            .await
            .is_err()
    );
    // A misspelt parameter is refused before anything runs.
    assert!(
        handle(
            &core,
            Actor::User,
            ask(
                "provider_sharing_set",
                json!({"account": "hosted", "on": true})
            )
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn a_newer_state_outlives_its_offer_and_no_older_answer_replaces_it() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    let account = stand.preset.sign_in.clone();
    let mut on = offered(json!(1), true);
    on["revision"] = json!(6);
    stand.service.lock().sharing = Some(on.clone());
    assert_eq!(shown(&core, &presets).await[0].revision, 6);
    // Turned off and offered no more, as of a newer revision: nothing shown,
    // but the state is held.
    stand.service.lock().sharing =
        Some(json!({"offered": false, "enabled": false, "version": 1, "revision": 7}));
    assert!(shown(&core, &presets).await.is_empty());
    let all = offers_in(&core, &presets).await;
    assert_eq!(all.accounts, std::slice::from_ref(&account));
    assert_eq!(all.offers[0].revision, 7);
    // An older answer, read or to a change, as a slow reply brings it, is
    // never passed on.
    stand.service.lock().sharing_answer = Some((200, Vec::new(), on.clone()));
    assert!(shown(&core, &presets).await.is_empty());
    let answer = respond(&core, &presets, &account, true, json!(1))
        .await
        .unwrap();
    assert_eq!(answer["offer"]["revision"], 7);
    assert_eq!(answer["offer"]["enabled"], false);
    // Nor once a read fails, which shows nothing but forgets nothing.
    stand.service.lock().sharing_answer =
        Some((500, Vec::new(), json!({"error": {"message": "broken"}})));
    let failed = offers_in(&core, &presets).await;
    assert_eq!(failed.accounts, std::slice::from_ref(&account));
    assert!(failed.offers.is_empty());
    // A service that fails is told apart from one that offers nothing.
    assert_eq!(failed.unreachable, std::slice::from_ref(&account));
    stand.service.lock().sharing_answer = Some((404, Vec::new(), json!({})));
    let nothing = offers_in(&core, &presets).await;
    assert!(nothing.offers.is_empty() && nothing.unreachable.is_empty());
    stand.service.lock().sharing_answer = Some((200, Vec::new(), on.clone()));
    assert!(shown(&core, &presets).await.is_empty());
    assert_eq!(
        core.state.sharing.accounts(),
        BTreeSet::from([account.clone()])
    );
    // Only removing the provider forgets it.
    let providers = std::mem::take(&mut core.state.config.lock().providers);
    let gone = offers_in(&core, &presets).await;
    assert!(gone.accounts.is_empty() && gone.offers.is_empty());
    assert!(core.state.sharing.accounts().is_empty());
    core.state.config.lock().providers = providers;
    assert_eq!(shown(&core, &presets).await[0].revision, 6);
}

#[tokio::test]
async fn another_sign_in_s_state_replaces_the_last_whatever_its_revision() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    let account = stand.preset.sign_in.clone();
    let mut off = offered(json!(1), false);
    off["revision"] = json!(9);
    stand.service.lock().sharing = Some(off);
    shown(&core, &presets).await;
    // The first person answers here, which is noted too.
    respond(&core, &presets, &account, true, json!(1))
        .await
        .unwrap();
    let first = shown(&core, &presets).await.remove(0);
    assert!(first.enabled && first.asked);
    assert_eq!(first.revision, 10);
    // Signed out, and in again, as someone else, whose sharing the service
    // never recorded.
    let session = core.state.sign_ins.get(&account).unwrap();
    session.sign_out().await.unwrap();
    assert!(shown(&core, &presets).await.is_empty());
    crate::first_run_tests::sign_in_with(&stand, &session).await;
    {
        let mut service = stand.service.lock();
        service.sharing = Some(offered(json!(1), false));
        service.sharing_subject = "subject-b".into();
    }
    let second = shown(&core, &presets).await.remove(0);
    assert!(
        second.sign_in > first.sign_in,
        "{} > {}",
        second.sign_in,
        first.sign_in
    );
    assert_eq!(second.revision, 0);
    assert_eq!(second.subject.as_deref(), Some("subject-b"));
    assert!(!second.enabled);
    assert!(
        !second.asked,
        "the new sign-in is asked, whatever was noted"
    );
    // An answer shown to the first sign-in is refused here, before anything
    // is sent.
    let puts = stand.service.lock().sharing_puts.len();
    let stale = Shown {
        sign_in: first.sign_in,
        version: json!(1),
        epoch: first.epoch.clone(),
        subject: first.subject.clone(),
    };
    let refused = set_in(&core, &presets, &account, true, stale.clone())
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("signed in again"),
        "{refused:#}"
    );
    assert_eq!(stand.service.lock().sharing_puts.len(), puts);
    // And one naming the first person's account, as a window that missed
    // the sign-in sends, the service refuses: the new state shows, and the
    // new person's sharing stays off.
    let changed = set_in(
        &core,
        &presets,
        &account,
        true,
        Shown {
            sign_in: second.sign_in,
            ..stale
        },
    )
    .await
    .unwrap();
    assert_eq!(changed["changed"], true);
    assert_eq!(changed["offer"]["subject"], "subject-b");
    assert_eq!(
        stand.service.lock().sharing.as_ref().unwrap()["enabled"],
        false
    );
    assert!(!shown(&core, &presets).await[0].enabled);
}

#[tokio::test]
async fn an_answer_to_a_state_the_service_moved_past_is_shown_the_new_one() {
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let presets = [stand.preset.clone()];
    let core = signed_in_core(&stand, root.path()).await;
    let account = stand.preset.sign_in.clone();
    stand.service.lock().sharing = Some(offered(json!(1), false));
    let before = shown(&core, &presets).await.remove(0);
    assert!(before.epoch.is_some() && before.subject.is_some());
    assert_eq!(before.email.as_deref(), Some("person@example.com"));
    // Another answer lands, from another window or computer.
    {
        let mut service = stand.service.lock();
        let held = service.sharing.as_mut().unwrap();
        held["enabled"] = json!(true);
        held["revision"] = json!(1);
    }
    let answer = respond(&core, &presets, &account, false, json!(1))
        .await
        .unwrap();
    // Refused, never sent again on its own: the new state shows to answer.
    assert_eq!(answer["changed"], true);
    assert_eq!(answer["offer"]["enabled"], true);
    assert_eq!(answer["offer"]["revision"], 1);
    assert_eq!(stand.service.lock().sharing_puts.len(), 1);
    let put = stand.service.lock().sharing_puts[0].clone();
    assert_eq!(put["epoch"], json!(before.epoch.clone().unwrap()));
    assert_eq!(put["account"], json!(before.subject.clone().unwrap()));
    assert_eq!(
        stand.service.lock().sharing.as_ref().unwrap()["enabled"],
        true
    );
}

#[tokio::test]
async fn a_session_bound_to_a_sign_in_hands_out_nothing_once_it_changes() {
    use river_pilot_harness::SessionAuth;
    let root = tempfile::tempdir().unwrap();
    let stand = stand().await;
    let core = signed_in_core(&stand, root.path()).await;
    let session = core.state.sign_ins.get(&stand.preset.sign_in).unwrap();
    let bound = crate::sharing::Bound::new(session.clone(), session.epoch());
    assert!(bound.credentials(None).await.is_ok());
    session.sign_out().await.unwrap();
    crate::first_run_tests::sign_in_with(&stand, &session).await;
    // Neither a token nor a refresh after a rejected one, as a retry asks,
    // for the sign-in that replaced it.
    assert!(bound.credentials(None).await.is_err());
    assert!(bound.credentials(Some("access-1")).await.is_err());
    let current = crate::sharing::Bound::new(session.clone(), session.epoch());
    assert!(current.credentials(None).await.is_ok());
}
