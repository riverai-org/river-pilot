use std::sync::Arc;

use river_pilot_harness::Credential;

use super::*;
use crate::{
    app::{Events, Install, NoopPlatform, State},
    config::Config,
    oauth::tests as stand_in,
    store::Store,
};

/// A preset whose sign-in is an OAuth server's, if this build has one.
fn oauth_preset() -> Option<&'static crate::provider::Preset> {
    crate::provider::presets()
        .iter()
        .find(|preset| preset.oauth.is_some() && !preset.sign_in.is_empty())
}

fn sign_in(issuer: &str) -> SignInConfig {
    SignInConfig {
        name: "Stand-in".into(),
        issuer: issuer.into(),
        client_id: "river-pilot".into(),
        ..SignInConfig::default()
    }
}

#[test]
fn a_sign_in_of_no_preset_adds_the_sign_in_alone() {
    let patch = addition(
        &Config::default(),
        "stand-in",
        sign_in("https://auth.example"),
        None,
    )
    .unwrap();
    assert_eq!(
        patch["signIns"]["stand-in"]["issuer"],
        "https://auth.example"
    );
    assert!(patch.get("providers").is_none(), "{patch}");
    // A preset named for another server is not taken.
    if let Some(preset) = oauth_preset() {
        let patch = addition(
            &Config::default(),
            &preset.sign_in,
            sign_in("https://auth.example"),
            Some(preset),
        )
        .unwrap();
        assert_eq!(
            patch["signIns"][&preset.sign_in]["issuer"],
            "https://auth.example"
        );
        assert!(patch.get("providers").is_none(), "{patch}");
    }
}

#[test]
fn a_presets_sign_in_adds_its_providers_ahead_unless_one_uses_the_account() {
    let Some(preset) = oauth_preset() else {
        return;
    };
    let oauth = preset.oauth.clone().unwrap();
    let mut current = Config::default();
    // An existing provider already holds the first template's id.
    let mut taken = preset.providers[0].clone();
    taken.credential = Credential::Env("KEY".into());
    current.providers = vec![taken.clone()];
    let patch = addition(&current, &preset.sign_in, oauth.clone(), Some(preset)).unwrap();
    assert_eq!(
        patch["signIns"][&preset.sign_in],
        serde_json::to_value(&oauth).unwrap()
    );
    let providers: Vec<crate::provider::Provider> =
        serde_json::from_value(patch["providers"].clone()).unwrap();
    assert_eq!(providers.len(), preset.providers.len() + 1);
    assert_eq!(providers[0].id, format!("{}-2", preset.providers[0].id));
    assert_eq!(providers.last().unwrap(), &taken);
    // A provider that already uses the account: the sign-in alone.
    let mut using = taken;
    using.credential = Credential::Session(preset.sign_in.clone());
    current.providers = vec![using];
    let patch = addition(&current, &preset.sign_in, oauth, Some(preset)).unwrap();
    assert!(patch.get("providers").is_none(), "{patch}");
}

#[test]
fn provider_ids_are_numbered_past_those_taken() {
    let taken = ["a".to_owned(), "a-2".to_owned()];
    assert_eq!(unique_id("b", &taken), "b");
    assert_eq!(unique_id("a", &taken), "a-3");
}

#[test]
fn the_wire_names_each_op_and_never_shows_a_token() {
    let op = Op::Handoff(Box::new(Handoff {
        account: "stand-in".into(),
        handoff: "h".into(),
        config: sign_in("https://auth.example"),
        preset: None,
        explicit: false,
        since: None,
        epoch: Some("e".into()),
        grant: Some(Grant {
            issuer: "https://auth.example".into(),
            client_id: "river-pilot".into(),
            access_token: crate::oauth::Secret::new("access-secret".into()),
            refresh_token: Some(crate::oauth::Secret::new("refresh-secret".into())),
            expires_in: Some(900),
        }),
        error: None,
    }));
    let wire = serde_json::to_value(Request::LinkedSignIn {
        op: Box::new(op.clone()),
    })
    .unwrap();
    assert_eq!(wire["request"], "linked_sign_in");
    assert_eq!(wire["op"]["op"], "handoff");
    assert_eq!(wire["op"]["grant"]["accessToken"], "access-secret");
    let back: Request = serde_json::from_value(wire).unwrap();
    assert_eq!(back.requires(), Some(link::LINKED_SIGN_IN));
    let shown = format!("{back:?}");
    assert!(
        !shown.contains("access-secret") && !shown.contains("refresh-secret"),
        "{shown}"
    );
    // A hand-off is never sent twice; asking where a host stands may be.
    assert!(!back.replay_safe());
    let release = Request::LinkedSignIn {
        op: Box::new(Op::Release {
            account: "stand-in".into(),
        }),
    };
    assert!(!release.replay_safe());
    let standing = Request::LinkedSignIn {
        op: Box::new(Op::Standing {
            account: "stand-in".into(),
            issuer: "https://auth.example".into(),
            client_id: "river-pilot".into(),
            explicit: false,
            epoch: None,
            handoff: Some("h".into()),
        }),
    };
    assert!(standing.replay_safe());
}

/// What a hand-off whose answer the link lost became, as its host says:
/// kept stays, still being taken waits, and anything else is revoked.
#[test]
fn a_lost_hand_off_is_settled_by_what_its_host_says_of_it() {
    let said = |handoff: Option<Received>, signed_in_by: Option<&str>| Standing {
        signed_in: signed_in_by.is_some(),
        signed_in_by: signed_in_by.map(|handoff| SignedInBy {
            host: "laptop".into(),
            name: "Laptop".into(),
            handoff: handoff.into(),
            epoch: None,
        }),
        handoff: handoff.map(|received| received.name().to_owned()),
        ..Standing::default()
    };
    // Still being taken when the link gave up on it: asked again later,
    // never revoked under the host.
    assert_eq!(
        settlement("h", &said(Some(Received::Processing), None)),
        Settlement::Wait
    );
    assert_eq!(
        settlement("h", &said(Some(Received::Kept), Some("h"))),
        Settlement::Kept
    );
    assert_eq!(
        settlement("h", &said(Some(Received::Refused), None)),
        Settlement::Revoke
    );
    // A host that restarted since knows nothing of it: kept only if its
    // session is the one it made.
    assert_eq!(settlement("h", &said(None, Some("h"))), Settlement::Kept);
    assert_eq!(
        settlement("h", &said(None, Some("other"))),
        Settlement::Revoke
    );
    assert_eq!(settlement("h", &said(None, None)), Settlement::Revoke);
}

/// A daemon whose window is gone: what it emits goes nowhere.
struct Silent;

impl Events for Silent {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

/// A daemon in `root` set up for the stand-in server's sign-in `test`.
fn receiver(root: &std::path::Path, issuer: &str) -> Core {
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "test".into(),
    };
    let config = Config {
        sign_ins: [("test".to_owned(), stand_in::config(issuer))].into(),
        keep_awake: false,
        ..Config::default()
    };
    let state = Arc::new(State::new(install, Store::open(root).unwrap(), config, None).unwrap());
    Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform))
}

/// The person on the linked host signs this daemon out while it is
/// storing a session that host handed it: the sign-out wins. The session
/// is refused, the host is told so when it asks about the hand-off, and
/// neither it nor a later hand-off signs this daemon in again.
#[tokio::test]
async fn a_sign_out_from_the_linked_host_wins_over_a_hand_off_being_stored() {
    let server = stand_in::server().await;
    server.mock.lock().exchanges = true;
    let laptop_root = tempfile::tempdir().unwrap();
    let laptop = stand_in::signed_in(&server, &laptop_root).await;
    let root = tempfile::tempdir().unwrap();
    let vm = receiver(root.path(), &server.issuer);
    let session = vm.state.sign_ins.get("test").unwrap();
    let handoff = |id: &str, grant: Grant| {
        Op::Handoff(Box::new(Handoff {
            account: "test".into(),
            handoff: id.into(),
            config: stand_in::config(&server.issuer),
            preset: None,
            explicit: false,
            since: Some(session.epoch()),
            epoch: laptop.sign_in_id(),
            grant: Some(grant),
            error: None,
        }))
    };
    let gate = session.gate("adopt:checked");
    let grant = laptop.exchange("vm").await.unwrap().grant;
    let storing = tokio::spawn({
        let (vm, op) = (vm.clone(), handoff("first", grant));
        async move { answer(&vm, "laptop-host", op).await }
    });
    gate.reached.notified().await;
    let releasing = tokio::spawn({
        let vm = vm.clone();
        async move {
            answer(
                &vm,
                "laptop-host",
                Op::Release {
                    account: "test".into(),
                },
            )
            .await
        }
    });
    for _ in 0..500 {
        if session.is_declined() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(session.is_declined(), "the sign-out never began");
    gate.release.notify_one();
    assert!(storing.await.unwrap().is_err());
    releasing.await.unwrap().unwrap();
    assert!(!session.status().signed_in);
    // The laptop, asking what became of it, hears it was refused: it
    // revokes it.
    let standing: Standing = serde_json::from_value(
        answer(
            &vm,
            "laptop-host",
            Op::Standing {
                account: "test".into(),
                issuer: server.issuer.clone(),
                client_id: "river-pilot-test".into(),
                explicit: false,
                epoch: laptop.sign_in_id(),
                handoff: Some("first".into()),
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(standing.handoff.as_deref(), Some("refused"));
    assert!(standing.declined && !standing.wanted, "{standing:?}");
    // A later automatic hand-off is refused too.
    let later = laptop.exchange("vm").await.unwrap().grant;
    assert!(
        answer(&vm, "laptop-host", handoff("second", later))
            .await
            .is_err()
    );
    assert!(!session.status().signed_in);
}

/// The person signs this daemon out after it told the linked host it
/// wanted a session, while that host makes one on the person's earlier
/// word: the later sign-out wins, and the session is refused.
#[tokio::test]
async fn a_sign_out_after_the_linked_host_asked_wins_over_its_hand_off() {
    let server = stand_in::server().await;
    server.mock.lock().exchanges = true;
    let laptop_root = tempfile::tempdir().unwrap();
    let laptop = stand_in::signed_in(&server, &laptop_root).await;
    let root = tempfile::tempdir().unwrap();
    let vm = receiver(root.path(), &server.issuer);
    let session = vm.state.sign_ins.get("test").unwrap();
    let asked: Standing = serde_json::from_value(
        answer(
            &vm,
            "laptop-host",
            Op::Standing {
                account: "test".into(),
                issuer: server.issuer.clone(),
                client_id: "river-pilot-test".into(),
                explicit: true,
                epoch: laptop.sign_in_id(),
                handoff: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(asked.wanted && asked.version.is_some(), "{asked:?}");
    // The person signs out here while the laptop makes the session.
    session.sign_out().await.unwrap();
    let grant = laptop.exchange("vm").await.unwrap().grant;
    let handed = answer(
        &vm,
        "laptop-host",
        Op::Handoff(Box::new(Handoff {
            account: "test".into(),
            handoff: "late".into(),
            config: stand_in::config(&server.issuer),
            preset: None,
            explicit: true,
            since: asked.version,
            epoch: laptop.sign_in_id(),
            grant: Some(grant),
            error: None,
        })),
    )
    .await;
    assert!(handed.is_err());
    assert!(!session.status().signed_in);
    assert!(session.is_declined());
}

/// The same, for a sign-in this daemon did not have when the linked host
/// asked: set up, signed in and signed out here before the session made on
/// the person's earlier word arrives, it is refused.
#[tokio::test]
async fn a_sign_in_set_up_and_signed_out_after_the_linked_host_asked_refuses_its_hand_off() {
    let server = stand_in::server().await;
    server.mock.lock().exchanges = true;
    let laptop_root = tempfile::tempdir().unwrap();
    let laptop = stand_in::signed_in(&server, &laptop_root).await;
    let root = tempfile::tempdir().unwrap();
    let install = Install {
        root: root.path().into(),
        resource_dir: root.path().into(),
        system_config_dir: root.path().into(),
        version: "test".into(),
    };
    let state = Arc::new(
        State::new(
            install,
            Store::open(root.path()).unwrap(),
            Config {
                keep_awake: false,
                ..Config::default()
            },
            None,
        )
        .unwrap(),
    );
    let vm = Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform));
    let asked: Standing = serde_json::from_value(
        answer(
            &vm,
            "laptop-host",
            Op::Standing {
                account: "test".into(),
                issuer: server.issuer.clone(),
                client_id: "river-pilot-test".into(),
                explicit: true,
                epoch: laptop.sign_in_id(),
                handoff: None,
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{error:#}")),
    )
    .unwrap();
    assert!(asked.wanted, "{asked:?}");
    assert_eq!(asked.version, Some(0));
    // Meanwhile it is set up here, signed in, and the person signs out.
    vm.state
        .sign_ins
        .configure(&[("test".to_owned(), stand_in::config(&server.issuer))].into());
    let session = vm.state.sign_ins.get("test").unwrap();
    let first = laptop.exchange("vm").await.unwrap().grant;
    session
        .adopt(
            first,
            crate::oauth::SignedInBy {
                host: "desk-host".into(),
                name: "Desk".into(),
                handoff: "desk".into(),
                epoch: None,
            },
            false,
        )
        .await
        .unwrap();
    session.sign_out().await.unwrap();
    // The session made on the person's earlier word arrives.
    let late = laptop.exchange("vm").await.unwrap().grant;
    let handed = answer(
        &vm,
        "laptop-host",
        Op::Handoff(Box::new(Handoff {
            account: "test".into(),
            handoff: "late".into(),
            config: stand_in::config(&server.issuer),
            preset: None,
            explicit: true,
            since: asked.version,
            epoch: laptop.sign_in_id(),
            grant: Some(late.clone()),
            error: None,
        })),
    )
    .await;
    assert!(handed.is_err());
    assert!(!session.status().signed_in);
    assert!(session.is_declined());
    let revoked = server.mock.lock().revoked.clone();
    assert!(
        revoked
            .iter()
            .any(|form| form["token"] == late.refresh_token.as_ref().unwrap().expose())
    );
    // A session that does not say where this computer stood, after a
    // sign-out: refused, with what to do, and ended at the server.
    let unsaid = laptop.exchange("vm").await.unwrap().grant;
    for explicit in [false, true] {
        let handed = answer(
            &vm,
            "laptop-host",
            Op::Handoff(Box::new(Handoff {
                account: "test".into(),
                handoff: format!("unsaid-{explicit}"),
                config: stand_in::config(&server.issuer),
                preset: None,
                explicit,
                since: None,
                epoch: laptop.sign_in_id(),
                grant: Some(unsaid.clone()),
                error: None,
            })),
        )
        .await;
        let said = format!("{:#}", handed.unwrap_err());
        assert!(
            said.starts_with("Update River Pilot on laptop-host"),
            "{said}"
        );
        assert!(!session.status().signed_in);
    }
    let revoked = server.mock.lock().revoked.clone();
    assert!(
        revoked
            .iter()
            .any(|form| form["token"] == unsaid.refresh_token.as_ref().unwrap().expose())
    );
}

/// A host that never signed in starts at epoch 0, not "none": a session
/// that does not say where it stood is refused there too, and nothing is
/// added to its settings.
#[tokio::test]
async fn a_hand_off_that_does_not_say_where_a_fresh_host_stood_is_refused() {
    let server = stand_in::server().await;
    server.mock.lock().exchanges = true;
    let laptop_root = tempfile::tempdir().unwrap();
    let laptop = stand_in::signed_in(&server, &laptop_root).await;
    let root = tempfile::tempdir().unwrap();
    let install = Install {
        root: root.path().into(),
        resource_dir: root.path().into(),
        system_config_dir: root.path().into(),
        version: "test".into(),
    };
    let state = Arc::new(
        State::new(
            install,
            Store::open(root.path()).unwrap(),
            Config {
                keep_awake: false,
                ..Config::default()
            },
            None,
        )
        .unwrap(),
    );
    let fresh = Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform));
    let asked: Standing = serde_json::from_value(
        answer(
            &fresh,
            "laptop-host",
            Op::Standing {
                account: "test".into(),
                issuer: server.issuer.clone(),
                client_id: "river-pilot-test".into(),
                explicit: false,
                epoch: laptop.sign_in_id(),
                handoff: None,
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(asked.version, Some(0));
    let grant = laptop.exchange("fresh").await.unwrap().grant;
    let handed = answer(
        &fresh,
        "laptop-host",
        Op::Handoff(Box::new(Handoff {
            account: "test".into(),
            handoff: "unsaid".into(),
            config: stand_in::config(&server.issuer),
            preset: None,
            explicit: false,
            since: None,
            epoch: laptop.sign_in_id(),
            grant: Some(grant),
            error: None,
        })),
    )
    .await;
    let said = format!("{:#}", handed.unwrap_err());
    assert!(
        said.starts_with("Update River Pilot on laptop-host"),
        "{said}"
    );
    assert!(
        fresh.state.sign_ins.get("test").is_err(),
        "the sign-in was added"
    );
}

/// A linked host that answers every question with the words it holds, and
/// counts the questions.
struct Says(Mutex<(Value, usize)>);

impl crate::peers::Session for Says {
    fn request(
        &self,
        _: Request,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async {
            let mut says = self.0.lock();
            says.1 += 1;
            Ok(says.0.clone())
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"daemon": {"capabilities": [link::LINKED_SIGN_IN]}})
    }
}

/// What a server kept for new threads is shown where this daemon signed it
/// in, and only there. One from before it said so is not said to have kept
/// anything.
#[tokio::test]
async fn a_server_this_daemon_signed_in_says_what_it_kept() {
    let server = stand_in::server().await;
    let root = tempfile::tempdir().unwrap();
    drop(stand_in::signed_in(&server, &root).await);
    let laptop = receiver(root.path(), &server.issuer);
    assert!(laptop.state.sign_ins.get("test").unwrap().status().ready);
    let kept = json!({"model": "own-model (Own)", "command": "daemon sign-in", "shares": true});
    let mut here = json!({"host": laptop.state.host, "name": "Laptop", "handoff": "first"});
    let earlier = here.clone();
    here["epoch"] = json!(laptop.state.sign_ins.get("test").unwrap().sign_in_id());
    let mut desk = here.clone();
    desk["host"] = json!("desk");
    desk["name"] = json!("Desk");
    for (case, by, kept, shown) in [
        ("signed in here", Some(&here), Some(&kept), true),
        ("an older server", Some(&here), None, false),
        ("by an earlier sign-in", Some(&earlier), Some(&kept), false),
        ("signed in by another", Some(&desk), Some(&kept), false),
        ("signed in there", None, Some(&kept), false),
    ] {
        let mut standing = json!({"signedIn": true, "wanted": false});
        for (field, value) in [("signedInBy", by), ("kept", kept)] {
            if let Some(value) = value {
                standing[field] = value.clone();
            }
        }
        let says = Arc::new(Says(Mutex::new((standing, 0))));
        let peer = Peer::new(case.into(), case.into(), says.clone());
        laptop.state.peers.register(Arc::new(peer)).unwrap();
        offer(&laptop, case, "test", false).await.unwrap();
        let given = || summary(&laptop)["hosts"][case]["test"]["given"].clone();
        let expected = kept.filter(|_| shown);
        assert_eq!(given().get("kept"), expected, "{case}: {}", given());

        // Its settings changed, and with them the model: that is said no more.
        says.0.lock().0["kept"].take();
        for event in ["river-pilot-chatgpt", "river-pilot-config"] {
            crate::peers::receive(&laptop, case, event, &json!({})).unwrap();
        }
        for _ in 0..if shown { 1000 } else { 20 } {
            if says.0.lock().1 > 1 && given().get("kept").is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(given().get("kept"), None, "{case}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(says.0.lock().1, if shown { 2 } else { 1 }, "{case}");
    }
}

/// What a server kept is shown as soon as it has taken its session, for which
/// it is waited for while it asks its providers.
#[tokio::test]
async fn a_hand_off_s_answer_says_what_the_server_kept() {
    let server = stand_in::server().await;
    server.mock.lock().exchanges = true;
    let root = tempfile::tempdir().unwrap();
    drop(stand_in::signed_in(&server, &root).await);
    let laptop = receiver(root.path(), &server.issuer);
    let kept = json!({"model": "own-model (Own)", "command": "daemon sign-in", "shares": true});
    for (host, kept) in [("vm-1", Some(&kept)), ("an older server", None)] {
        let mut says = json!({"signedIn": false, "wanted": true, "version": 0});
        if let Some(kept) = kept {
            says["kept"] = kept.clone();
        }
        let says = Arc::new(Says(Mutex::new((says, 0))));
        let peer = Peer::new(host.into(), host.into(), says.clone());
        laptop.state.peers.register(Arc::new(peer)).unwrap();
        offer(&laptop, host, "test", false).await.unwrap();
        assert_eq!(says.0.lock().1, 2, "asked, then handed over");
        let given = &summary(&laptop)["hosts"][host]["test"]["given"];
        assert_eq!(given["kind"], "signed_in", "{given}");
        assert_eq!(given.get("kept"), kept, "{given}");
    }
    let handed = json!({
        "op": "handoff",
        "account": "test",
        "handoff": "first",
        "config": stand_in::config(&server.issuer),
    });
    let op = Box::new(serde_json::from_value(handed).unwrap());
    let waits = Request::LinkedSignIn { op }.peer_timeout();
    assert!(waits > Some(crate::providers::LISTING_TIMEOUT * 2));
}
