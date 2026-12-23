//! Signing in with a code where nothing is set up, against the stand-in
//! authorization server, each daemon with a config file and a data directory
//! of its own.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use reqwest::Url;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::{
    app::{Events, Install, NoopPlatform, State},
    config::Config,
    linked_sign_in::{Op, answer},
    oauth::{
        Session,
        tests::{self as stand_in, Server, open_code_page, parameter, shown_code},
    },
    phones::PhoneTestGuard,
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

/// A daemon with nothing set up, and the first-run preset with its sign-in
/// moved to the stand-in server.
struct Host {
    root: TempDir,
    server: Server,
    presets: [Preset; 1],
    core: Core,
    _config: PhoneTestGuard,
}

impl Host {
    async fn new() -> Self {
        let config = crate::phones::lock_for_test().await;
        let server = stand_in::server().await;
        open_code_page(&server);
        let mut preset = crate::first_run_tests::first_run().clone();
        preset.oauth = Some(stand_in::config(&server.issuer));
        let root = tempfile::tempdir().unwrap();
        let install = Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        };
        let state = State::new(
            install,
            Store::open(root.path()).unwrap(),
            Config {
                keep_awake: false,
                ..Config::default()
            },
            None,
        )
        .unwrap();
        let core = Core::new(Arc::new(state), Arc::new(Silent), Arc::new(NoopPlatform));
        crate::phones::own_core_for_test(&core);
        Self {
            root,
            server,
            presets: [preset],
            core,
            _config: config,
        }
    }

    /// The account the preset signs in to.
    fn account(&self) -> &str {
        &self.presets[0].sign_in
    }

    fn sign_ins(&self) -> &SignIns {
        &self.core.state.sign_ins
    }

    async fn begin(&self) -> Result<Url> {
        let page = begin_code(&self.core, &self.presets, self.account()).await?;
        Ok(Url::parse(&page)?)
    }

    /// What the server's page shows once `url`'s sign-in is approved.
    fn shown(&self, url: &Url) -> String {
        format!("{}#{}", shown_code(&self.server, url), self.server.issuer)
    }

    fn finish(&self, url: &Url) -> Result<()> {
        self.sign_ins()
            .finish_code(self.account(), &self.shown(url))
    }

    /// The status once no sign-in is in progress.
    async fn settled(&self) -> Status {
        for _ in 0..1000 {
            let status = self.sign_ins().status(self.account()).unwrap();
            if !status.pending {
                return status;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("the sign-in never settled");
    }

    fn config_file(&self) -> PathBuf {
        crate::config::file_for(&self.core)
    }

    /// The config file, and every file under `sign-ins`, as they are.
    fn disk(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for entry in std::fs::read_dir(self.root.path().join("sign-ins"))
            .into_iter()
            .flatten()
        {
            let path = entry.unwrap().path();
            files.insert(path.clone(), std::fs::read(path).unwrap());
        }
        if let Ok(config) = std::fs::read(self.config_file()) {
            files.insert(self.config_file(), config);
        }
        files
    }

    fn session_file(&self) -> PathBuf {
        let name = format!("sign-ins/{}.json", self.account());
        self.root.path().join(name)
    }

    fn saved_config(&self) -> Config {
        crate::config::load(&self.config_file()).unwrap()
    }

    /// The refresh tokens the server was told to end.
    fn revoked(&self) -> Vec<String> {
        let mock = self.server.mock.lock();
        mock.revoked
            .iter()
            .map(|form| form["token"].clone())
            .collect()
    }

    /// Where this daemon says it stands, to a linked host that asks.
    async fn standing(&self) -> Value {
        let op = Op::Standing {
            account: self.account().into(),
            issuer: self.server.issuer.clone(),
            client_id: "river-pilot-test".into(),
            explicit: true,
            epoch: None,
            handoff: None,
        };
        answer(&self.core, "laptop", op).await.unwrap()
    }

    /// Changes the settings as Settings does.
    async fn patch(&self, patch: Value) {
        assert!(
            crate::config::patch_with(&self.core, |_| Ok(Some(patch)))
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn a_host_with_nothing_set_up_signs_in_and_is_set_up_only_then() {
    let host = Host::new().await;
    let before = host.disk();
    let hold = Arc::new(tokio::sync::Notify::new());
    host.server.mock.lock().hold_code = Some(hold.clone());
    assert!(host.sign_ins().status(host.account()).is_err());

    let url = host.begin().await.unwrap();
    assert_eq!(
        parameter(&url, "redirect_uri"),
        format!("{}/oauth/code", host.server.issuer)
    );
    let status = host.sign_ins().status(host.account()).unwrap();
    assert!(status.pending && status.awaiting_code, "{status:?}");
    assert_eq!(host.disk(), before);

    // Redeeming the code, still nothing is written.
    host.finish(&url).unwrap();
    while host.server.mock.lock().token_requests.is_empty() {
        tokio::task::yield_now().await;
    }
    let status = host.sign_ins().status(host.account()).unwrap();
    assert!(status.pending && !status.awaiting_code, "{status:?}");
    assert!(host.begin().await.is_err());
    assert_eq!(host.disk(), before);

    hold.notify_one();
    let status = host.settled().await;
    assert!(status.ready, "{status:?}");
    let redeemed = host.server.mock.lock().token_requests[0].clone();
    assert_eq!(redeemed["device_name"], parameter(&url, "device_name"));
    assert_eq!(redeemed["redirect_uri"], parameter(&url, "redirect_uri"));
    assert!(host.sign_ins().staged.lock().is_empty());

    let saved = host.saved_config();
    assert_eq!(
        saved.sign_ins.get(host.account()),
        host.presets[0].oauth.as_ref(),
        "the preset's sign-in"
    );
    let added: Vec<&str> = saved
        .providers
        .iter()
        .take(host.presets[0].providers.len())
        .map(|provider| provider.id.as_str())
        .collect();
    let templates: Vec<&str> = host.presets[0]
        .providers
        .iter()
        .map(|provider| provider.id.as_str())
        .collect();
    assert_eq!(added, templates);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let session = std::fs::metadata(host.session_file()).unwrap();
        let mode = session.permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // A restart finds it signed in.
    let reopened = Session::open(
        host.root.path(),
        host.account(),
        host.presets[0].oauth.clone().unwrap(),
    )
    .unwrap();
    assert!(reopened.status().ready);
    assert!(host.revoked().is_empty());
}

/// However an attempt ends but by signing in, nothing on disk changed.
#[tokio::test]
async fn an_attempt_that_does_not_sign_in_leaves_nothing_behind() {
    let host = Host::new().await;
    host.patch(json!({"defaultWorkspace": host.root.path()}))
        .await;
    let before = host.disk();

    // Refused: the code was used up, expired, or for another computer.
    let url = host.begin().await.unwrap();
    let shown = host.shown(&url);
    host.server.mock.lock().codes.clear();
    host.sign_ins().finish_code(host.account(), &shown).unwrap();
    let status = host.settled().await;
    let error = status.error.unwrap();
    assert!(!status.signed_in && !status.ready);
    assert!(
        error.contains("Test Service did not accept the code"),
        "{error}"
    );
    assert_eq!(host.disk(), before);

    // Pasted wrong: the attempt goes on, until it is cancelled.
    let url = host.begin().await.unwrap();
    let shown = host.shown(&url);
    let (code, _) = shown.split_once('#').unwrap();
    for wrong in [code.to_owned(), format!("{code}#another")] {
        assert!(host.sign_ins().finish_code(host.account(), &wrong).is_err());
        assert!(
            host.sign_ins()
                .status(host.account())
                .unwrap()
                .awaiting_code
        );
    }
    host.sign_ins().cancel(host.account(), None).unwrap();
    let status = host.settled().await;
    assert_eq!(
        status.error.as_deref(),
        Some("Test Service sign-in was cancelled.")
    );
    let error = host
        .sign_ins()
        .finish_code(host.account(), &shown)
        .unwrap_err();
    assert_eq!(error.to_string(), "Test Service sign-in was cancelled.");
    assert_eq!(host.disk(), before);

    // Left, as by Ctrl+C, and started again.
    let left = host.begin().await.unwrap();
    let url = host.begin().await.unwrap();
    let error = host.finish(&left).unwrap_err().to_string();
    assert!(error.contains("another sign-in"), "{error}");
    assert_eq!(host.disk(), before);

    // Left until it times out.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    tokio::time::pause();
    tokio::time::advance(LOGIN_TIMEOUT).await;
    tokio::time::resume();
    let status = host.settled().await;
    assert_eq!(
        status.error.as_deref(),
        Some("Test Service sign-in timed out. Try again.")
    );
    let error = host.finish(&url).unwrap_err().to_string();
    assert_eq!(error, "Test Service sign-in timed out. Try again.");
    assert_eq!(host.disk(), before);

    // The server issued nothing in all that but could not have been asked
    // to end what it never issued.
    assert_eq!(host.server.mock.lock().token_requests.len(), 1);
    assert!(host.revoked().is_empty());
    assert!(host.sign_ins().get(host.account()).is_err());
}

#[tokio::test]
async fn a_server_that_cannot_yet_says_so_and_starts_nothing() {
    let host = Host::new().await;
    let before = host.disk();
    host.server.mock.lock().code_page = None;
    let error = host.begin().await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Test Service does not support signing in from a terminal yet"
    );
    assert!(host.sign_ins().status(host.account()).is_err());
    assert_eq!(host.disk(), before);
    // An account of no preset is still none.
    let error = begin_code(&host.core, &host.presets, "nobody")
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "No sign-in named \"nobody\" is configured"
    );
}

/// The account was set up here some other way while its person signed in:
/// what is there now stays, and the new session is ended at the server.
#[tokio::test]
async fn an_account_set_up_meanwhile_is_left_as_it_is() {
    let host = Host::new().await;
    let url = host.begin().await.unwrap();
    let theirs = crate::oauth::SignInConfig {
        name: "Theirs".into(),
        ..host.presets[0].oauth.clone().unwrap()
    };
    host.patch(json!({"signIns": {host.account(): theirs}}))
        .await;
    // Set up, the account is its own again until the code is pasted.
    let status = host.sign_ins().status(host.account()).unwrap();
    assert!(!status.pending, "{status:?}");
    let before = host.disk();
    host.finish(&url).unwrap();
    let status = host.settled().await;
    assert!(!status.signed_in, "{status:?}");
    let error = status.error.unwrap();
    assert!(error.contains("was set up on this computer"), "{error}");
    assert_eq!(host.revoked(), ["refresh-1"]);
    assert_eq!(host.disk(), before);
    assert_eq!(host.saved_config().sign_ins[host.account()].name, "Theirs");
}

/// Signed in, removed from the settings, and signed in again in one run: the
/// account's one session is used again, and the grant it still held is ended.
#[tokio::test]
async fn an_account_removed_and_signed_in_again_keeps_one_session() {
    let host = Host::new().await;
    host.finish(&host.begin().await.unwrap()).unwrap();
    assert!(host.settled().await.ready);
    let first = host.sign_ins().get(host.account()).unwrap();
    host.patch(json!({"signIns": {host.account(): null}, "providers": []}))
        .await;
    assert!(host.sign_ins().get(host.account()).is_err());
    let removed = host.disk();

    let url = host.begin().await.unwrap();
    assert_eq!(host.disk(), removed);
    host.finish(&url).unwrap();
    assert!(host.settled().await.ready);
    let second = host.sign_ins().get(host.account()).unwrap();
    assert!(Arc::ptr_eq(&first.0, &second.0));
    assert_eq!(host.revoked(), ["refresh-1"]);
    let saved = std::fs::read_to_string(host.session_file()).unwrap();
    assert!(saved.contains("refresh-2"));
}

/// A sign-out while the new session is being kept wins over it.
#[tokio::test]
async fn a_sign_out_wins_over_a_session_being_kept() {
    let host = Host::new().await;
    host.finish(&host.begin().await.unwrap()).unwrap();
    assert!(host.settled().await.ready);
    let session = host.sign_ins().get(host.account()).unwrap();
    session.sign_out().await.unwrap();
    host.patch(json!({"signIns": {host.account(): null}, "providers": []}))
        .await;

    let gate = session.gate("install:entered");
    host.finish(&host.begin().await.unwrap()).unwrap();
    gate.reached.notified().await;
    // Too late to cancel, but not to sign out.
    host.sign_ins().cancel(host.account(), None).unwrap();
    assert!(host.sign_ins().status(host.account()).unwrap().pending);
    session.sign_out().await.unwrap();
    gate.release.notify_one();
    let status = host.settled().await;
    assert!(!status.signed_in, "{status:?}");
    assert_eq!(host.revoked(), ["refresh-1", "refresh-2"]);
    assert!(!host.session_file().exists());
}

/// What the person changes once the account is set up, and before its session
/// is kept, wins over that session too: another server, which must never hold
/// it, or a sign-out, whatever else is changed after it.
#[tokio::test]
async fn a_change_as_the_account_is_set_up_wins_over_its_session() {
    for moved in [true, false] {
        let host = Host::new().await;
        host.finish(&host.begin().await.unwrap()).unwrap();
        assert!(host.settled().await.ready);
        let session = host.sign_ins().get(host.account()).unwrap();
        session.sign_out().await.unwrap();
        host.patch(json!({"signIns": {host.account(): null}, "providers": []}))
            .await;

        let gate = session.gate("keep:added");
        host.finish(&host.begin().await.unwrap()).unwrap();
        gate.reached.notified().await;
        let mut changed = host.presets[0].oauth.clone().unwrap();
        if moved {
            changed.issuer = "https://elsewhere.example".into();
        } else {
            session.sign_out().await.unwrap();
            changed.name = "Renamed".into();
        }
        host.patch(json!({"signIns": {host.account(): changed}}))
            .await;
        gate.release.notify_one();
        let status = host.settled().await;
        assert!(!status.signed_in, "moved: {moved}, {status:?}");
        assert_eq!(host.revoked(), ["refresh-1", "refresh-2"]);
        assert!(!host.session_file().exists());
    }
}

/// A new session that cannot be saved leaves the one the account had before it
/// was last removed. That one says nothing of the sign-in that failed, so the
/// status does, until the next sign-in.
#[tokio::test]
async fn a_failed_sign_in_is_told_beside_an_earlier_session() {
    let host = Host::new().await;
    host.finish(&host.begin().await.unwrap()).unwrap();
    assert!(host.settled().await.ready);
    let session = host.sign_ins().get(host.account()).unwrap();
    host.patch(json!({"signIns": {host.account(): null}, "providers": []}))
        .await;

    let gate = session.gate("install:entered");
    host.finish(&host.begin().await.unwrap()).unwrap();
    gate.reached.notified().await;
    // No file can be saved where a folder is.
    std::fs::remove_file(host.session_file()).unwrap();
    std::fs::create_dir(host.session_file()).unwrap();
    gate.release.notify_one();
    let status = host.settled().await;
    assert!(status.ready && status.attempt_error.is_some(), "{status:?}");
    assert_eq!(host.revoked(), ["refresh-2"]);

    std::fs::remove_dir(host.session_file()).unwrap();
    session.sign_out().await.unwrap();
    host.finish(&host.begin().await.unwrap()).unwrap();
    let status = host.settled().await;
    assert!(status.ready && status.attempt_error.is_none(), "{status:?}");
}

/// Once the account is set up, a new attempt starts there. It waits for one
/// begun before that is being finished, takes over from one that still waits
/// for its code, and is never told of how either ended.
#[tokio::test]
async fn an_attempt_from_before_the_set_up_never_answers_for_a_new_one() {
    for pasted in [true, false] {
        let host = Host::new().await;
        let hold = Arc::new(tokio::sync::Notify::new());
        let earlier = host.begin().await.unwrap();
        if pasted {
            host.server.mock.lock().hold_code = Some(hold.clone());
            host.finish(&earlier).unwrap();
            while host.server.mock.lock().token_requests.is_empty() {
                tokio::task::yield_now().await;
            }
        }
        let config = host.presets[0].oauth.clone().unwrap();
        host.patch(json!({"signIns": {host.account(): config}}))
            .await;
        if pasted {
            let error = host.begin().await.unwrap_err().to_string();
            assert!(error.contains("already in progress"), "{error}");
            host.server.mock.lock().hold_code = None;
            hold.notify_one();
            let error = host.settled().await.attempt_error.unwrap();
            assert!(error.contains("was set up on this computer"), "{error}");
        }
        let newer = host.begin().await.unwrap();
        if !pasted {
            assert!(host.finish(&earlier).is_err());
        }
        host.finish(&newer).unwrap();
        let status = host.settled().await;
        assert!(status.ready && status.attempt_error.is_none(), "{status:?}");
    }
}

/// Whoever reads the status only when told of a change, as Settings does,
/// reads at last that the sign-in is over.
#[tokio::test]
async fn the_end_of_an_attempt_is_told() {
    let host = Host::new().await;
    host.finish(&host.begin().await.unwrap()).unwrap();
    assert!(host.settled().await.ready);
    // Signed in still, so the new session replaces one, which is ended at
    // the server after the first word of the new one.
    host.patch(json!({"signIns": {host.account(): null}, "providers": []}))
        .await;
    let (tell, mut told) = tokio::sync::watch::channel(None);
    let state = Arc::downgrade(&host.core.state);
    host.sign_ins().set_notify(Arc::new(move |account, _, _| {
        let status = state.upgrade().map(|state| state.sign_ins.status(account));
        tell.send_replace(status.and_then(Result::ok));
    }));
    host.finish(&host.begin().await.unwrap()).unwrap();
    let over = told.wait_for(|status| status.as_ref().is_some_and(|status| !status.pending));
    let over = tokio::time::timeout(std::time::Duration::from_secs(10), over).await;
    let status = over.expect("no word of the end").unwrap().clone().unwrap();
    assert!(status.ready, "{status:?}");
}

/// A shell that gives up ends its own attempt alone, whether the attempt is
/// held in memory or is the account's own session's.
#[tokio::test]
async fn a_cancelled_attempt_is_the_one_named() {
    let host = Host::new().await;
    for set_up in [false, true] {
        if set_up {
            let config = host.presets[0].oauth.clone().unwrap();
            host.patch(json!({"signIns": {host.account(): config}}))
                .await;
        }
        let left = parameter(&host.begin().await.unwrap(), "state");
        let newer = parameter(&host.begin().await.unwrap(), "state");
        let cancel = |state: &str| {
            host.sign_ins().cancel(host.account(), Some(state)).unwrap();
            host.sign_ins().status(host.account()).unwrap().pending
        };
        assert!(cancel(&left), "set up: {set_up}");
        assert!(!cancel(&newer), "set up: {set_up}");
    }
    // Nothing here at all is no error either: the command takes a refusal to
    // mean a daemon that cannot be told which attempt.
    let nobody = host.sign_ins().cancel("nobody", Some("gone"));
    assert!(nobody.is_ok(), "{nobody:?}");
    assert!(host.sign_ins().cancel("nobody", None).is_err());
}

/// A linked host makes this one no session of its own while its person
/// signs it in.
#[tokio::test]
async fn a_linked_host_waits_for_a_sign_in_under_way() {
    let host = Host::new().await;
    assert_eq!(host.standing().await["wanted"], true);
    host.begin().await.unwrap();
    let standing = host.standing().await;
    assert_eq!(standing["wanted"], false);
    assert_eq!(
        standing["reason"],
        "Test Service sign-in is in progress here"
    );
    host.sign_ins().cancel(host.account(), None).unwrap();
    assert_eq!(host.standing().await["wanted"], true);
}

/// A provider in use only because its account is signed in is saved with
/// the new ones, not dropped by a list that does not know it.
#[tokio::test]
async fn a_default_provider_in_use_is_kept() {
    struct SignedIn;
    impl river_pilot_harness::SessionAuth for SignedIn {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> river_pilot_harness::tools::BoxFuture<
            'a,
            Result<river_pilot_harness::SessionCredentials>,
        > {
            Box::pin(async { bail!("no token in this test") })
        }
    }
    impl crate::providers::Account for SignedIn {
        fn ready(&self) -> bool {
            true
        }
        fn label(&self) -> String {
            "Default".into()
        }
    }
    // The ChatGPT preset, in a build that has it.
    let Some(preset) = crate::provider::presets()
        .iter()
        .find(|preset| preset.default && !preset.sign_in.is_empty())
    else {
        return;
    };
    let host = Host::new().await;
    host.core
        .state
        .catalog
        .accounts
        .register(&preset.sign_in, Arc::new(SignedIn));
    host.finish(&host.begin().await.unwrap()).unwrap();
    assert!(host.settled().await.ready);
    let saved = host.saved_config().providers;
    assert!(
        saved.iter().any(|provider| provider.preset == preset.id),
        "{saved:?}"
    );
    assert_eq!(saved[0].preset, host.presets[0].id);
}
