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
    linked_sign_in::{Op, answer, answer_as},
    oauth::{
        Gate, Session, SignInConfig,
        tests::{self as stand_in, Server, open_code_page, parameter, shown_code},
    },
    phones::PhoneTestGuard,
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
        let settings = Config {
            keep_awake: false,
            ..Config::default()
        };
        let core = Self::started(root.path(), settings);
        Self {
            root,
            server,
            presets: [preset],
            core,
            _config: config,
        }
    }

    /// A daemon as it starts over `root`, with nothing listed yet.
    fn started(root: &std::path::Path, settings: Config) -> Core {
        let install = Install {
            root: root.into(),
            resource_dir: root.into(),
            system_config_dir: root.into(),
            version: "test".into(),
        };
        let store = crate::stop_all_tests::locked_store(root).unwrap();
        let state = State::new(install, store, settings, None).unwrap();
        let core = Core::new(Arc::new(state), Arc::new(Silent), Arc::new(NoopPlatform));
        crate::phones::own_core_for_test(&core);
        core
    }

    /// The daemon after a restart.
    async fn restarted(mut self) -> Self {
        let settings = self.saved_config();
        let root = self.root.path();
        let started = || Ok(Self::started(root, settings));
        self.core = crate::stop_all_tests::reopen_with(self.core, started)
            .await
            .unwrap();
        self
    }

    /// The account the preset signs in to.
    fn account(&self) -> &str {
        &self.presets[0].sign_in
    }

    fn sign_ins(&self) -> &SignIns {
        &self.core.state.sign_ins
    }

    async fn begin(&self) -> Result<Url> {
        let page = begin_code(&self.core, &self.presets, self.account(), true).await?;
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

    // Left until it times out, which pastes that are refused put off no
    // more than none do.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    let shown = host.shown(&url);
    let (cut, _) = shown.rsplit_once('#').unwrap();
    let last = std::time::Duration::from_secs(1);
    tokio::time::pause();
    tokio::time::advance(LOGIN_TIMEOUT - last).await;
    for wrong in [
        "",
        "code",
        "a code#x",
        "code#another",
        &cut[..cut.len() - 1],
        &shown[..shown.len() - 1],
    ] {
        assert!(host.sign_ins().finish_code(host.account(), wrong).is_err());
        let status = host.sign_ins().status(host.account()).unwrap();
        assert!(status.awaiting_code, "{wrong}: {status:?}");
    }
    tokio::time::advance(last).await;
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
    let error = begin_code(&host.core, &host.presets, "nobody", true)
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
    // The account's own come after it.
    assert_eq!(saved.last().unwrap().preset, host.presets[0].id);
}

/// A server with a key of its own, where nobody chose a default model, starts
/// new threads on that key's model after a sign-in with a code as before it.
/// It makes the calls any command makes, one from before this one too.
#[tokio::test]
async fn a_server_with_its_own_key_stays_on_its_model() {
    let host = Host::new().await;
    let key = host.root.path().join("key");
    std::fs::write(&key, "a-key").unwrap();
    let mut theirs = json!(host.presets[0].providers[0]);
    theirs["models"] = json!({"fixed": ["their-model"]});
    let own = json!({
        "id": "own",
        "api": "responses",
        "baseUrl": "http://127.0.0.1:1/v1",
        "credential": format!("file:{}", key.display()),
        "models": {"fixed": ["own-model"]},
    });
    host.patch(json!({
        "signIns": {host.account(): host.presets[0].oauth},
        "providers": [own, theirs],
    }))
    .await;
    let new_thread = async || {
        let cwd = host.root.path().to_str().unwrap();
        let input = json!({"title": "New", "cwd": cwd, "humanCreated": true});
        let id = uuid::Uuid::new_v4().to_string();
        let created = crate::workflow::execute(&host.core, &id, "create", input, false);
        created.await.unwrap()["model"].take()
    };
    assert_eq!(new_thread().await, "own/own-model", "before the sign-in");

    let user = crate::action::Actor::User;
    let call = async |method: &str, params: Value| {
        crate::session::backend(&host.core, &user, method, params)
            .await
            .unwrap()
    };
    let page = call("sign_in_code_begin", json!({"account": host.account()})).await;
    let page = Url::parse(page.as_str().unwrap()).unwrap();
    let code = json!({"account": host.account(), "code": host.shown(&page)});
    call("sign_in_code_finish", code).await;
    assert!(host.settled().await.ready);
    assert_eq!(new_thread().await, "own/own-model", "after the sign-in");
}

/// A model of the host's own, which nobody chose as the default.
const OWN: &str = "own/own-model";

/// A provider's model list, answered over HTTP as a service does: 404 while
/// it has none.
#[derive(Clone, Default)]
struct Listing {
    url: String,
    models: Arc<parking_lot::Mutex<Vec<String>>>,
    /// Holds the next answer, as it was when it was asked for.
    gate: Arc<parking_lot::Mutex<Option<Arc<Gate>>>>,
}

impl Listing {
    async fn serving(models: &[&str]) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listing = Self {
            url: format!("http://{}/v1", listener.local_addr().unwrap()),
            ..Self::default()
        };
        listing.set(models);
        let answering = listing.clone();
        let app = axum::Router::new().fallback(async move || {
            let models = answering.models.lock().clone();
            let gate = answering.gate.lock().take();
            if let Some(gate) = gate {
                gate.reached.notify_one();
                gate.release.notified().await;
            }
            let entry = |id: &String| json!({"id": id, "object": "model", "owned_by": "x"});
            let data: Vec<Value> = models.iter().map(entry).collect();
            let status = match data.is_empty() {
                true => axum::http::StatusCode::NOT_FOUND,
                false => axum::http::StatusCode::OK,
            };
            (status, axum::Json(json!({"object": "list", "data": data})))
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        listing
    }

    fn set(&self, models: &[&str]) {
        *self.models.lock() = models.iter().map(|&model| model.to_owned()).collect();
    }

    fn hold(&self) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        *self.gate.lock() = Some(gate.clone());
        gate
    }

    /// Waits until `gate` holds an answer.
    async fn asked(gate: &Gate) {
        tokio::time::timeout(std::time::Duration::from_secs(10), gate.reached.notified())
            .await
            .expect("nothing got to the gate");
    }

    /// A provider of the settings that lists these, with no key.
    fn provider(&self, id: &str) -> Value {
        json!({
            "id": id,
            "name": id.to_uppercase(),
            "api": "responses",
            "baseUrl": self.url,
            "credential": "none",
        })
    }
}

/// A daemon with a provider of its own, and an account with a model to offer.
struct Served {
    host: Host,
    own: Listing,
    theirs: Listing,
}

impl std::ops::Deref for Served {
    type Target = Host;

    fn deref(&self) -> &Host {
        &self.host
    }
}

impl Served {
    async fn new(own: &[&str], theirs: &[&str]) -> Self {
        let mut host = Host::new().await;
        let (own, theirs) = (Listing::serving(own).await, Listing::serving(theirs).await);
        let account = &mut host.presets[0].providers;
        account.truncate(1);
        account[0].models = crate::provider::ModelSource {
            url: Some(format!("{}/models", theirs.url)),
            ..Default::default()
        };
        host.patch(json!({"providers": [own.provider("own")]}))
            .await;
        Self { host, own, theirs }
    }

    /// The account's `model`, by its full reference.
    fn their(&self, model: &str) -> String {
        format!("{}/{model}", self.presets[0].providers[0].id)
    }

    /// Sets the account up, signed out, with its providers ahead, as a window
    /// that signed in and out leaves it, and `default` as the default model.
    async fn set_up(&self, default: Value) {
        self.sign_in().await;
        self.call("sign_in_sign_out", json!({})).await;
        let mut providers = self.saved_config().providers;
        providers.reverse();
        self.patch(json!({"providers": providers, "defaultModel": default}))
            .await;
        assert_ne!(self.saved_config().providers[0].id, "own");
    }

    /// Moves every provider's address, so that none has been listed yet, nor
    /// its listing kept.
    async fn never_listed(&self) {
        let mut providers = self.saved_config().providers;
        for provider in &mut providers {
            let listing = provider.models.url.as_mut();
            let url = listing.unwrap_or(&mut provider.base_url);
            *url = url.replacen("/v1", "/v1/moved", 1);
        }
        self.patch(json!({"providers": providers})).await;
    }

    /// The models a new thread gets from a window and from a shell.
    async fn new_threads(&self) -> [String; 2] {
        [
            self.new_thread(true, None).await,
            self.new_thread(false, None).await,
        ]
    }

    /// The model a new thread gets that a `human` creates, or else an agent,
    /// who names `model`.
    async fn new_thread(&self, human: bool, model: Option<&str>) -> String {
        let input = json!({
            "model": model,
            "title": "New",
            "cwd": self.root.path().to_str().unwrap(),
            "humanCreated": human,
        });
        let id = uuid::Uuid::new_v4().to_string();
        let created = crate::workflow::execute(&self.core, &id, "create", input, false)
            .await
            .unwrap();
        created["model"].as_str().unwrap().to_owned()
    }

    /// A server started again, with the account signed in as a window leaves
    /// it, which sets no default. Both serve `model`, and new threads were on
    /// the server's own provider, if that is `known`.
    async fn started_beside_an_account(model: &str, known: bool) -> Self {
        let mut host = Self::new(&[model], &[model]).await;
        host.sign_in().await;
        host.patch(json!({"defaultModel": null})).await;
        if known {
            assert_eq!(host.new_thread(true, None).await, format!("own/{model}"));
        } else {
            host.never_listed().await;
        }
        host.host = host.host.restarted().await;
        assert!(!host.saved_config().default_model_explicit && host.signed_in());
        host
    }

    /// Signs in with a code, as `sign-in code` does.
    async fn sign_in(&self) {
        self.finish(&self.begin().await.unwrap()).unwrap();
        let status = self.settled().await;
        assert!(status.ready, "{status:?}");
    }

    async fn try_call(&self, method: &str, mut params: Value) -> Result<Value> {
        params["account"] = json!(self.account());
        let user = crate::action::Actor::User;
        crate::session::backend(&self.core, &user, method, params).await
    }

    async fn call(&self, method: &str, params: Value) -> Value {
        self.try_call(method, params).await.unwrap()
    }

    /// What `sign-in` says of new threads.
    async fn default(&self) -> Value {
        self.call("sign_in_default", json!({})).await
    }

    /// Signs out as `sign-in sign-out` does: the model it says they are on.
    async fn sign_out(&self) -> Value {
        let out = json!({"moveThreads": true});
        self.call("sign_in_sign_out", out).await["model"]["reference"].take()
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.config_file()).unwrap()
    }
}

/// Before the account can be used at all, and after a restart, new threads
/// stay on the model the host had, though nobody had chosen it.
#[tokio::test]
async fn a_model_the_host_had_stays_the_one_new_threads_use() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    // The account is set up here once, so that its session has a gate.
    host.sign_in().await;
    let session = host.sign_ins().get(host.account()).unwrap();
    session.sign_out().await.unwrap();
    host.patch(json!({
        "signIns": {host.account(): null},
        "providers": [host.own.provider("own")],
        "defaultModel": null,
    }))
    .await;
    let gate = session.gate("keep:added");
    host.finish(&host.begin().await.unwrap()).unwrap();
    gate.reached.notified().await;
    assert_eq!(host.new_threads().await, [OWN, OWN]);
    assert_eq!(host.saved_config().default_model, OWN);
    gate.release.notify_one();
    assert!(host.settled().await.ready);

    assert_eq!(host.new_threads().await, [OWN, OWN]);
    let reloaded = host.saved_config();
    assert!(reloaded.default_model_explicit);
    assert_eq!(reloaded.default_model, OWN);
    assert_eq!(reloaded.providers[0].id, "own");
    let default = host.default().await;
    let theirs = json!({
        "reference": host.their("hosted-model"),
        "name": "hosted-model",
        "provider": host.presets[0].name,
        "account": host.account(),
    });
    let own = json!({
        "reference": OWN,
        "name": "own-model",
        "provider": "OWN",
        "account": null,
    });
    assert_eq!(
        default,
        json!({"model": own, "offer": theirs, "kept": true})
    );

    // A provider added later, ahead of the others and with the built-in
    // default, does not move them either.
    let later = Listing::serving(&[&Config::default().default_model]).await;
    let mut providers = vec![later.provider("later")];
    providers.extend(reloaded.providers.iter().map(|provider| json!(provider)));
    host.patch(json!({"providers": providers})).await;
    assert_eq!(host.new_threads().await, [OWN, OWN]);
}

/// With no model of its own to use, a host starts new threads on the
/// account's, though its providers come last, and records nothing.
#[tokio::test]
async fn a_host_with_no_working_model_uses_the_account_s() {
    for own in [None, Some("env:RIVER_PILOT_TEST_KEY_THAT_IS_NEVER_SET")] {
        let host = Served::new(&["own-model"], &["hosted-model"]).await;
        let mut provider = host.own.provider("own");
        provider["credential"] = json!(own);
        let providers: Vec<Value> = own.map(|_| provider).into_iter().collect();
        host.patch(json!({"providers": providers})).await;
        host.sign_in().await;
        let theirs = host.their("hosted-model");
        let default = host.default().await;
        assert_eq!(default["model"]["reference"], json!(theirs));
        assert_eq!(default["model"]["account"], json!(host.account()));
        assert_eq!(default["kept"], json!(false));
        assert_eq!(host.new_threads().await, [theirs.as_str(), &theirs]);
        assert!(!host.saved_config().default_model_explicit);
    }
}

/// A default someone chose stays, whether it works or not, and is not one the
/// sign-in kept. Named with no provider, it stays on the provider it was on,
/// though the account serves one by that name too, and though nothing had
/// been listed yet. That holds for an account set up here before, too, whose
/// providers come first.
#[tokio::test]
async fn a_chosen_default_stays() {
    for (chosen, stays) in [
        ("own/chosen", "own/chosen"),
        ("own/not-listed", "own/not-listed"),
        ("chosen", "own/chosen"),
    ] {
        for set_up in [false, true] {
            let host = Served::new(&["own-model", "chosen"], &["chosen", "not-listed"]).await;
            match set_up {
                true => host.set_up(json!(chosen)).await,
                false => host.patch(json!({"defaultModel": chosen})).await,
            }
            host.never_listed().await;
            // A save would drop the comment.
            let before = format!("# Mine\n{}", host.config_text());
            std::fs::write(host.config_file(), &before).unwrap();
            host.sign_in().await;
            assert_eq!(host.new_threads().await, [stays, stays], "{chosen}");
            let saved = host.saved_config();
            assert_eq!(saved.default_model, stays, "{chosen}");
            let default = host.default().await;
            assert_eq!(default["model"]["reference"], json!(stays), "{chosen}");
            assert_eq!(default["kept"], json!(false), "{chosen}");
            if !set_up {
                assert_eq!(saved.providers[0].id, "own", "{chosen}");
            } else if chosen == stays {
                // Nothing to record: the file is not even written again.
                assert_eq!(host.config_text(), before);
            }
        }
    }
}

/// A bare default is the first provider's that serves it, as a new thread
/// takes it, however slowly that one answers.
#[tokio::test]
async fn the_first_provider_that_serves_the_default_keeps_it() {
    let built_in = Config::default().default_model;
    let host = Served::new(&[&built_in], &["hosted-model"]).await;
    let second = Listing::serving(&[&built_in]).await;
    let providers = [host.own.provider("own"), second.provider("second")];
    host.patch(json!({"providers": providers})).await;
    let gate = host.own.hold();
    host.finish(&host.begin().await.unwrap()).unwrap();
    Listing::asked(&gate).await;
    // Long enough for the second to have answered.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    gate.release.notify_one();
    assert!(host.settled().await.ready);
    assert_eq!(host.saved_config().default_model, format!("own/{built_in}"));
}

/// What the person changes while the providers are asked is theirs: the
/// model to keep is found again by the settings as they are then, and only
/// one the sign-in itself recorded counts as kept.
#[tokio::test]
async fn settings_changed_meanwhile_are_kept_to() {
    for set_up in [false, true] {
        for case in ["chosen", "same", "cleared", "removed"] {
            let host = Served::new(&["own-model", "chosen"], &["hosted-model"]).await;
            let second = Listing::serving(&["second-model"]).await;
            // The bare name is one that has to be asked about.
            let first = match case {
                "cleared" => json!("chosen"),
                _ => Value::Null,
            };
            match set_up {
                true => host.set_up(first).await,
                false => host.patch(json!({"defaultModel": first})).await,
            }
            host.never_listed().await;
            let gate = host.own.hold();
            host.finish(&host.begin().await.unwrap()).unwrap();
            Listing::asked(&gate).await;
            let (patch, stays, kept) = match case {
                "chosen" => (json!({"defaultModel": "own/chosen"}), "own/chosen", false),
                "same" => (json!({"defaultModel": OWN}), OWN, false),
                "cleared" => (json!({"defaultModel": null}), OWN, true),
                // The account's own providers would go with it.
                _ if set_up => continue,
                _ => {
                    let providers = json!({"providers": [second.provider("second")]});
                    (providers, "second/second-model", true)
                }
            };
            host.patch(patch).await;
            gate.release.notify_one();
            assert!(host.settled().await.ready, "{case}");
            assert_eq!(host.saved_config().default_model, stays, "{case}");
            assert_eq!(host.default().await["kept"], json!(kept), "{case}");
        }
    }
}

/// A sign-in that is cancelled or signed out of while the providers are asked
/// changes nothing, and one whose settings cannot be saved is not kept:
/// either way the session its server issued is ended there.
#[tokio::test]
async fn a_sign_in_that_is_not_kept_changes_nothing_and_ends_its_session() {
    for set_up in [false, true] {
        for case in ["cancelled", "signed out", "unsaved"] {
            if !set_up && case != "cancelled" {
                continue;
            }
            let host = Served::new(&["own-model"], &["hosted-model"]).await;
            if set_up {
                host.set_up(Value::Null).await;
            }
            host.never_listed().await;
            let revoked = host.revoked().len();
            let mut before = host.config_text();
            let gate = host.own.hold();
            host.finish(&host.begin().await.unwrap()).unwrap();
            Listing::asked(&gate).await;
            match case {
                "cancelled" => host.sign_ins().cancel(host.account(), None).unwrap(),
                "signed out" => drop(host.call("sign_in_sign_out", json!({})).await),
                _ => {
                    before = "defaultModel = [".into();
                    std::fs::write(host.config_file(), &before).unwrap();
                }
            }
            gate.release.notify_one();
            for _ in 0..1000 {
                if host.revoked().len() > revoked {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert_eq!(host.revoked().len(), revoked + 1, "{case}, {set_up}");
            assert_eq!(host.config_text(), before, "{case}, {set_up}");
            assert!(!host.settled().await.ready, "{case}, {set_up}");
        }
    }
}

/// Providers here that use the account already stay as they are.
#[tokio::test]
async fn providers_that_use_the_account_already_stay() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    let mut using = host.theirs.provider("using");
    using["credential"] = json!(format!("session:{}", host.account()));
    let providers = [using, host.own.provider("own")];
    host.patch(json!({"providers": providers})).await;
    host.sign_in().await;
    let saved = host.saved_config();
    let ids: Vec<&str> = saved.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["using", "own"]);
    assert_eq!(saved.default_model, OWN);
}

/// The person's answer, and what becomes of it: it stays through a session
/// that ends and is signed in to again, and goes with a sign-out, which
/// leaves new threads the model the host had.
#[tokio::test]
async fn an_answer_lasts_until_the_account_is_signed_out() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    host.sign_in().await;
    // Kept, and signed in to again: nothing more to ask.
    assert_eq!(host.sign_out().await, json!(OWN));
    assert_eq!(host.new_threads().await, [OWN, OWN]);
    host.sign_in().await;
    let default = host.default().await;
    assert_eq!(default["model"]["reference"], json!(OWN));
    assert_eq!(default["kept"], json!(false));

    let theirs = host.their("hosted-model");
    host.call("sign_in_default", json!({"model": theirs})).await;
    assert_eq!(host.new_threads().await, [theirs.as_str(), &theirs]);
    let session = host.sign_ins().get(host.account()).unwrap();
    session
        .0
        .inner
        .lock()
        .credentials
        .as_mut()
        .unwrap()
        .requires_reauth = true;
    host.sign_in().await;
    assert_eq!(host.saved_config().default_model, theirs);
    assert_eq!(host.default().await["kept"], json!(false));

    // A window's sign-out leaves the default for the window to show.
    host.call("sign_in_sign_out", json!({})).await;
    assert_eq!(host.saved_config().default_model, theirs);
    host.sign_in().await;
    assert_eq!(host.sign_out().await, json!(OWN));
    assert_eq!(host.new_threads().await, [OWN, OWN]);
    // And a sign-in after that keeps it again.
    host.sign_in().await;
    assert_eq!(host.saved_config().default_model, OWN);
    assert_eq!(host.default().await["kept"], json!(true));
}

/// A sign-out moves new threads only off a model the account alone serves,
/// says the one they are on then, and leaves any other default as it is.
#[tokio::test]
async fn a_sign_out_moves_new_threads_only_if_it_must() {
    for (chosen, saved, now) in [
        // On the account by its provider's name, or with none.
        (Some("hosted-model"), None, OWN),
        (Some("theirs"), None, OWN),
        // Served by both under one name: it stays the choice it was.
        (Some("chosen"), Some("chosen"), "own/chosen"),
        (
            Some("own/not-listed"),
            Some("own/not-listed"),
            "own/not-listed",
        ),
        (None, None, OWN),
    ] {
        let host = Served::new(
            &["own-model", "chosen"],
            &["hosted-model", "theirs", "chosen"],
        )
        .await;
        host.set_up(Value::Null).await;
        host.sign_in().await;
        let default = match chosen {
            Some("hosted-model") => json!(host.their("hosted-model")),
            chosen => json!(chosen),
        };
        host.patch(json!({"defaultModel": default})).await;
        host.never_listed().await;
        assert_eq!(host.sign_out().await, json!(now), "{chosen:?}");
        let config = host.saved_config();
        let explicit = config
            .default_model_explicit
            .then_some(config.default_model);
        assert_eq!(explicit.as_deref(), saved, "{chosen:?}");
        assert_eq!(host.new_threads().await[0], now, "{chosen:?}");
    }
}

/// A sign-out that fails leaves the default, one the person changes as it
/// goes on is theirs, and a provider that is out of reach serves new threads
/// once it is back.
#[tokio::test]
async fn a_sign_out_never_costs_a_choice_or_strands_new_threads() {
    let host = Served::new(&["own-model", "chosen"], &["hosted-model"]).await;
    host.sign_in().await;
    let theirs = json!({"defaultModel": host.their("hosted-model")});
    host.patch(theirs.clone()).await;
    let session = host.sign_ins().get(host.account()).unwrap();
    std::fs::create_dir(session.declined_path()).unwrap();
    let before = host.config_text();
    let out = json!({"moveThreads": true});
    assert!(host.try_call("sign_in_sign_out", out).await.is_err());
    assert_eq!(host.config_text(), before);
    std::fs::remove_dir(session.declined_path()).unwrap();

    host.never_listed().await;
    let gate = host.own.hold();
    let changed = async {
        Listing::asked(&gate).await;
        host.patch(json!({"defaultModel": "own/chosen"})).await;
        gate.release.notify_one();
    };
    let (model, ()) = tokio::join!(host.sign_out(), changed);
    assert_eq!(model, json!("own/chosen"));
    assert_eq!(host.saved_config().default_model, "own/chosen");

    host.sign_in().await;
    host.patch(theirs).await;
    host.own.set(&[]);
    host.never_listed().await;
    assert_eq!(host.sign_out().await, Value::Null);
    host.own.set(&["own-model"]);
    host.never_listed().await;
    assert_eq!(host.new_threads().await[0], OWN);
}

/// A default that names no provider, which the host's own may serve too, is
/// not taken for the account's while the host's own does not answer.
#[tokio::test]
async fn a_sign_out_in_an_outage_keeps_a_choice_it_cannot_place() {
    // Also with a third that works, for new threads to move to.
    for beside in [false, true] {
        let host = Served::new(&["own-model", "chosen"], &["chosen"]).await;
        host.set_up(Value::Null).await;
        host.sign_in().await;
        host.patch(json!({"defaultModel": "chosen"})).await;
        let third = Listing::serving(&["third-model"]).await;
        if beside {
            let mut providers = json!(host.saved_config().providers);
            let all = providers.as_array_mut().unwrap();
            all.push(third.provider("third"));
            host.patch(json!({"providers": providers})).await;
        }
        host.own.set(&[]);
        host.never_listed().await;
        assert_eq!(host.new_threads().await[0], host.their("chosen"));
        assert_eq!(host.sign_out().await, Value::Null, "{beside}");
        assert_eq!(host.saved_config().default_model, "chosen", "{beside}");
        host.own.set(&["own-model", "chosen"]);
        host.never_listed().await;
        assert_eq!(host.new_threads().await[0], "own/chosen", "{beside}");
    }
}

/// Once the account's session is gone, nothing says that it served a default
/// that names no provider. It did if no other provider here could: each is
/// usable, answers, and lists it not. Else the default stays.
#[tokio::test]
async fn a_sign_out_without_a_session_finds_whose_the_default_was() {
    for (case, moves) in [
        ("ended", true),
        ("unsaved", true),
        ("another account", false),
        ("needs a key", false),
        ("outage", false),
        ("removed meanwhile", false),
        ("not in the settings", false),
    ] {
        let host = Served::new(&["own-model"], &["maker/theirs"]).await;
        host.set_up(Value::Null).await;
        host.sign_in().await;
        let mut providers = json!(host.saved_config().providers);
        let all = providers.as_array_mut().unwrap();
        let mut third = Listing::serving(&["third-model"]).await.provider("third");
        match case {
            "another account" => {
                let second = json!({"second": stand_in::config(&host.server.issuer)});
                host.patch(json!({"signIns": second})).await;
                third["credential"] = json!("session:second");
                all.push(third);
            }
            "needs a key" => {
                third["credential"] = json!("env:RIVER_PILOT_TEST_KEY_NOBODY_SETS");
                third["models"] = json!({"fixed": ["third-model"]});
                all.push(third);
            }
            // One that works beside it, for new threads to move to.
            "outage" | "removed meanwhile" => all.push(third),
            "not in the settings" => all.retain(|provider| provider["id"] == "own"),
            _ => {}
        }
        // A second one, so that the only provider is not sent any name.
        if case == "not in the settings" {
            all.push(Listing::serving(&["b"]).await.provider("other"));
        }
        host.patch(json!({"providers": providers, "defaultModel": "maker/theirs"}))
            .await;
        let session = host.sign_ins().get(host.account()).unwrap();
        if case == "unsaved" {
            // Settings that do not read are never saved over.
            let settings = host.config_text();
            std::fs::write(host.config_file(), "not [ settings").unwrap();
            let out = json!({"moveThreads": true});
            host.try_call("sign_in_sign_out", out).await.unwrap_err();
            std::fs::write(host.config_file(), settings).unwrap();
            assert!(!session.status().signed_in);
        } else {
            host.server.mock.lock().refuse = true;
            if let Some(credentials) = &mut session.0.inner.lock().credentials {
                credentials.expires_at = Some(0);
            }
            let renewed = river_pilot_harness::SessionAuth::credentials(&session, None).await;
            assert!(renewed.is_err() && session.status().requires_reauth);
        }
        host.never_listed().await;
        if case == "outage" {
            host.own.set(&[]);
        }
        let gate = (case == "removed meanwhile").then(|| host.own.hold());
        let changed = async {
            if let Some(gate) = gate {
                Listing::asked(&gate).await;
                let mut left = json!(host.saved_config().providers);
                left.as_array_mut().unwrap().pop();
                host.patch(json!({"providers": left})).await;
                gate.release.notify_one();
            }
        };
        let (model, ()) = tokio::join!(host.sign_out(), changed);
        let config = host.saved_config();
        assert!(!session.status().signed_in, "{case}");
        assert_eq!(config.default_model_explicit, !moves, "{case}");
        if moves {
            assert_eq!(model, json!(OWN), "{case}");
            assert_eq!(host.new_threads().await, [OWN, OWN], "{case}");
        } else {
            assert_eq!(config.default_model, "maker/theirs", "{case}");
            assert_eq!(model, Value::Null, "{case}");
        }
    }
}

/// A sign-out goes by the settings it saves against, not those it began with:
/// it names a provider added meanwhile, which does not keep new threads on a
/// model only the account served, and takes no default for the account's once
/// the account has no provider.
#[tokio::test]
async fn a_sign_out_goes_by_the_settings_as_they_are() {
    for case in ["chosen", "added", "removed"] {
        let host = Served::new(&["own-model"], &["theirs"]).await;
        let second = Listing::serving(&["second-model"]).await;
        host.set_up(Value::Null).await;
        host.sign_in().await;
        let first = match case {
            // One that is only asked about once signed out.
            "chosen" => host.their("theirs"),
            _ => "theirs".into(),
        };
        host.patch(json!({"defaultModel": first})).await;
        host.never_listed().await;
        let theirs = json!(host.saved_config().providers[0]);
        let own = json!(host.saved_config().providers[1]);
        let second = second.provider("second");
        let (patch, saved, now) = match case {
            "chosen" => (
                json!({"providers": [theirs, own, second], "defaultModel": "second/second-model"}),
                Some("second/second-model"),
                json!(["second/second-model", "SECOND"]),
            ),
            "added" => (
                json!({"providers": [theirs, own, second]}),
                None,
                json!([OWN, "OWN"]),
            ),
            _ => (
                json!({"providers": [own]}),
                Some("theirs"),
                json!([null, null]),
            ),
        };
        let gate = host.own.hold();
        let changed = async {
            Listing::asked(&gate).await;
            host.patch(patch).await;
            gate.release.notify_one();
        };
        let out = host.call("sign_in_sign_out", json!({"moveThreads": true}));
        let (out, ()) = tokio::join!(out, changed);
        let model = &out["model"];
        assert_eq!(
            json!([model["reference"], model["provider"]]),
            now,
            "{case}"
        );
        let config = host.saved_config();
        let explicit = config
            .default_model_explicit
            .then_some(config.default_model);
        assert_eq!(explicit.as_deref(), saved, "{case}");
    }
}

/// A saved key replaced while the providers are asked ends their listing:
/// they are asked again with the new one, not taken to serve nothing.
#[cfg(unix)]
#[tokio::test]
async fn a_key_replaced_meanwhile_is_asked_with_again() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    let secrets = Arc::new(crate::api_keys::MemorySecrets::default());
    let save = |key: &str| {
        let mut own = host.own.provider("own");
        own["credential"] = json!(format!("token:{key}"));
        let patch = json!({"providers": [own]});
        let path = host.config_file();
        crate::config::patch_at_keeping_keys_in(&host.core, secrets.clone(), &path, patch).unwrap();
    };
    save("first");
    let before = host.config_text();
    let gate = host.own.hold();
    host.finish(&host.begin().await.unwrap()).unwrap();
    Listing::asked(&gate).await;
    save("second");
    assert_eq!(host.config_text(), before, "only the key is another");
    gate.release.notify_one();
    assert!(host.settled().await.ready);
    assert_eq!(host.saved_config().default_model, OWN);
    assert_eq!(host.default().await["kept"], json!(true));
}

/// An attempt a newer one took over from says nothing of what that one kept.
#[tokio::test]
async fn an_attempt_that_is_over_leaves_what_a_newer_one_kept() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    host.set_up(Value::Null).await;
    let revoked = host.revoked().len();
    let session = host.sign_ins().get(host.account()).unwrap();
    let gate = session.gate("login:issued");
    host.finish(&host.begin().await.unwrap()).unwrap();
    Listing::asked(&gate).await;
    host.sign_ins().cancel(host.account(), None).unwrap();
    host.sign_in().await;
    assert_eq!(host.default().await["kept"], json!(true));
    gate.release.notify_one();
    for _ in 0..1000 {
        if host.revoked().len() > revoked {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(host.revoked().len(), revoked + 1);
    assert_eq!(host.default().await["kept"], json!(true));
}

/// An account set up here already is signed in to by its own session: that
/// keeps the model too, a code that is refused changes nothing, and a window
/// that signs in with a code is left to show the model itself.
#[tokio::test]
async fn an_account_set_up_here_keeps_the_model_the_host_had() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    host.set_up(Value::Null).await;
    let before = host.config_text();
    let url = host.begin().await.unwrap();
    let state = parameter(&url, "state");
    let refused = format!("no-such-code#{state}#{}", host.server.issuer);
    host.sign_ins()
        .finish_code(host.account(), &refused)
        .unwrap();
    assert!(!host.settled().await.ready);
    assert_eq!(host.config_text(), before);

    // A command from before this one says nothing of the default.
    let page = begin_code(&host.core, &host.presets, host.account(), false).await;
    host.finish(&page.unwrap().parse().unwrap()).unwrap();
    assert!(host.settled().await.ready);
    assert_eq!(host.new_threads().await, [OWN, OWN]);
    assert_eq!(host.default().await["kept"], json!(true));

    // Settings offers a code where the sign-in names its own page.
    let mut named = host.presets[0].oauth.clone().unwrap();
    named.code_redirect = Some("https://auth.example/code".into());
    host.patch(json!({"signIns": {host.account(): named}, "defaultModel": null}))
        .await;
    for (keep_default, explicit) in [(false, false), (true, true)] {
        host.call("sign_in_sign_out", json!({})).await;
        let page = begin_code(&host.core, &host.presets, host.account(), keep_default).await;
        host.finish(&page.unwrap().parse().unwrap()).unwrap();
        assert!(host.settled().await.ready);
        assert_eq!(host.saved_config().default_model_explicit, explicit);
    }
}

/// A server's only provider is sent whatever name the default is, listed or
/// not: a chosen one stays there, though the account lists it too, and is
/// sent as it was, a nickname as well. One that names the account's own
/// provider, gone since, is the account's again.
#[tokio::test]
async fn the_only_provider_keeps_a_chosen_name_it_does_not_list() {
    for (chosen, answers) in [
        ("chosen", false),
        ("maker/chosen", false),
        ("chosen", true),
        ("nick", true),
    ] {
        let host = Served::new(&["own-model"], &["chosen", "maker/chosen", "a-nick"]).await;
        host.patch(json!({"defaultModel": chosen})).await;
        if !answers {
            host.own.set(&[]);
        }
        let sent = async |catalog: &crate::providers::Catalog| {
            let config = host.saved_config();
            let model = catalog.default_for_create(&config).await.unwrap();
            let route = catalog.route(&config, &model).await.unwrap();
            (route.provider.id, route.model)
        };
        let catalog = &host.core.state.catalog;
        let to_own = ("own".to_owned(), chosen.to_owned());
        assert_eq!(sent(catalog).await, to_own, "{chosen}");
        host.sign_in().await;
        assert_eq!(sent(catalog).await, to_own, "{chosen}");
        // As after a restart, with nothing listed yet.
        let started = crate::providers::Catalog::new(catalog.accounts.clone());
        assert_eq!(sent(&started).await, to_own, "{chosen}");
        let own = format!("own/{chosen}");
        assert_eq!(host.new_threads().await, [own.as_str(), &own]);
        assert_eq!(host.default().await["kept"], json!(false), "{chosen}");
    }
    for answers in [true, false] {
        let host = Served::new(&["own-model"], &["hosted-model"]).await;
        let theirs = host.their("hosted-model");
        host.patch(json!({"defaultModel": theirs})).await;
        if !answers {
            host.own.set(&[]);
        }
        host.sign_in().await;
        assert_eq!(host.saved_config().default_model, theirs);
        assert_eq!(host.new_threads().await[0], theirs);
    }
}

/// A sign-in that fails or is stopped as its session is saved has recorded
/// the default already: the next one still asks, and once one has finished
/// none does again, whatever the answer.
#[tokio::test]
async fn a_sign_in_that_did_not_finish_leaves_the_question_to_the_next() {
    for (case, set_up) in [
        ("unwritable", true),
        ("unwritable", false),
        ("cancelled", true),
        // Too late to cancel for a new account, but not to sign out.
        ("signed out", false),
    ] {
        for yes in [false, true] {
            let what = format!("{case}, set up: {set_up}, yes: {yes}");
            let host = Served::new(&["own-model"], &["hosted-model"]).await;
            host.set_up(Value::Null).await;
            let session = host.sign_ins().get(host.account()).unwrap();
            if !set_up {
                host.patch(json!({
                    "signIns": {host.account(): null},
                    "providers": [host.own.provider("own")],
                }))
                .await;
            }
            host.sign_ins().kept.lock().clear();
            let revoked = host.revoked().len();
            // No file can be saved where a folder is.
            let folder = host.session_file();
            let gate = match case {
                "unwritable" => {
                    std::fs::create_dir(&folder).unwrap();
                    None
                }
                "cancelled" => Some(session.gate("save:written")),
                _ => Some(session.gate("install:entered")),
            };
            host.finish(&host.begin().await.unwrap()).unwrap();
            if let Some(gate) = gate {
                Listing::asked(&gate).await;
                match case {
                    "cancelled" => host.sign_ins().cancel(host.account(), None).unwrap(),
                    _ => session.sign_out().await.unwrap(),
                }
                gate.release.notify_one();
            }
            for _ in 0..1000 {
                if host.revoked().len() > revoked {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert!(host.revoked().len() > revoked, "{what}");
            assert!(!host.settled().await.ready, "{what}");
            assert_eq!(host.saved_config().default_model, OWN, "{what}");
            if case == "unwritable" {
                std::fs::remove_dir(&folder).unwrap();
            }

            host.sign_in().await;
            assert_eq!(host.default().await["kept"], json!(true), "{what}");
            assert_eq!(host.new_threads().await, [OWN, OWN], "{what}");
            if yes {
                let theirs = json!({"model": host.their("hosted-model")});
                host.call("sign_in_default", theirs).await;
            }
            host.call("sign_in_sign_out", json!({})).await;
            host.sign_in().await;
            assert_eq!(host.default().await["kept"], json!(false), "{what}");
        }
    }
}

/// A default nobody chose that its own provider refuses, as an older
/// installer left with an account signed out since, is no model to keep: it
/// stays automatic, so that signing back in to that account mends it. One
/// chosen by name stands.
#[tokio::test]
async fn a_default_its_provider_refuses_is_not_kept() {
    struct Seat(std::sync::atomic::AtomicBool);
    impl river_pilot_harness::SessionAuth for Seat {
        fn credentials<'a>(
            &'a self,
            _: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async { anyhow::bail!("signed out") })
        }
    }
    impl crate::providers::Account for Seat {
        fn ready(&self) -> bool {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn label(&self) -> String {
            "Seat".into()
        }
        fn excludes_fixed_model(&self, model: &str) -> bool {
            model == "gpt-5.5"
        }
    }
    for (default, chosen) in [("gpt-5.5", false), ("seat/gpt-5.5", true)] {
        let host = Served::new(&["own-model"], &["hosted-model"]).await;
        let seat = Arc::new(Seat(false.into()));
        let accounts = &host.core.state.catalog.accounts;
        accounts.register("seat", seat.clone());
        let mut provider = host.own.provider("seat");
        provider["credential"] = json!("session:seat");
        provider["models"] = json!({"fixed": ["gpt-5.5", "gpt-5.5-mini"]});
        host.patch(json!({"providers": [provider], "defaultModel": default}))
            .await;
        host.sign_in().await;
        let config = host.saved_config();
        assert_eq!(config.default_model, default);
        assert_eq!(config.default_model_explicit, chosen);
        assert_eq!(host.default().await["kept"], json!(false));
        seat.0.store(true, std::sync::atomic::Ordering::SeqCst);
        let model = if chosen { default } else { "seat/gpt-5.5-mini" };
        assert_eq!(host.new_threads().await, [model, model]);
    }
}

/// Working out what a server would be on without an account lists what it
/// would have then, which is for that alone: the model it remembers is still
/// the one its new threads are on.
#[tokio::test]
async fn what_a_server_would_be_on_is_not_remembered() {
    for chosen in [false, true] {
        let host = Served::new(&["own-model"], &["hosted-model"]).await;
        host.sign_in().await;
        let theirs = json!(host.saved_config().providers.last().unwrap());
        let on_theirs = json!(host.their("hosted-model"));
        let own = host.own.provider("own");
        let default = if chosen { &on_theirs } else { &Value::Null };
        host.patch(json!({"providers": [theirs, own], "defaultModel": default}))
            .await;
        assert_eq!(json!(host.new_threads().await[0]), on_theirs);
        let file = host.root.path().join(crate::saved_listing::FILE);
        let read = || serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap();
        let config = host.core.state.config.lock().clone();
        crate::app::models(&config, &host.core.state.catalog, false)
            .await
            .unwrap();
        let before = read();
        assert_eq!(before["inUse"], Value::Null, "nor is an account's model");
        let (model, unset) = host
            .core
            .state
            .catalog
            .without(&config, host.account())
            .await;
        assert_eq!((model.as_deref(), unset), (Some(OWN), chosen));
        assert_eq!(read(), before);
    }
}

impl Served {
    /// A server set up for the account, whose new threads were on `OWN`
    /// though nobody had chosen it, restarted when its own provider answers
    /// with `models`. The account then signs in, passed on by a `linked`
    /// desktop or from a shell: whether it says that the model was kept.
    async fn restarted_and_signed_in(models: &[&str], linked: bool) -> (Self, bool) {
        let mut host = Self::new(&["own-model"], &["hosted-model"]).await;
        let config = stand_in::config(&host.server.issuer);
        let mut theirs = json!(host.presets[0].providers[0]);
        theirs["credential"] = json!(format!("session:{}", host.account()));
        host.patch(json!({
            "signIns": {host.account(): config},
            "providers": [theirs, host.own.provider("own")],
        }))
        .await;
        assert_eq!(host.new_threads().await, [OWN, OWN]);
        host.own.set(models);
        host.host = host.host.restarted().await;
        assert!(!host.saved_config().default_model_explicit);
        let kept = if linked {
            let since = host.stands(SERVER).await["version"].clone();
            let handed = host.hand_over(SERVER, &since, false, &config, None).await;
            handed.unwrap()["kept"]["model"] == "own-model (OWN)"
        } else {
            host.sign_in().await;
            host.default().await["kept"] == json!(true)
        };
        (host, kept)
    }
}

/// A server that restarted while its own provider is down keeps the model its
/// new threads were last on, though nobody had chosen it: a sign-in passed on
/// by a linked desktop, or made from a shell, says so and moves none. Once
/// that provider answers without the model, there is none to keep.
#[tokio::test]
async fn a_restarted_server_keeps_the_model_it_was_last_on() {
    let none_to_chat: &[&str] = &["text-embedding-3-small"];
    for (answer, linked) in [
        (&[][..], true),
        (&[], false),
        (none_to_chat, true),
        (none_to_chat, false),
    ] {
        let down = answer.is_empty();
        let (host, kept) = Served::restarted_and_signed_in(answer, linked).await;
        assert_eq!(kept, down, "linked: {linked}");
        let theirs = host.their("hosted-model");
        let now = if down { OWN } else { &theirs };
        assert_eq!(host.new_threads().await[0], now, "linked: {linked}");
    }
}

/// Where the server's own provider is down after a start, or slower than a
/// listing waits, a signed-in account gets no new thread of a person's, though
/// it serves the same model: they stay on the model they were on, and are still
/// there once that provider is back. An agent who names the default gets what is
/// served, and so does a person where no model is known.
#[tokio::test]
async fn an_account_gets_no_new_thread_for_an_outage_after_a_start() {
    let model = Config::default().default_model;
    let own = format!("own/{model}");
    for (known, down) in [(true, true), (true, false), (false, true)] {
        let host = Served::started_beside_an_account(&model, known).await;
        let theirs = host.their(&model);
        let expected = if known { &own } else { &theirs };
        let gate = host.own.hold();
        if down {
            host.own.set(&[]);
            gate.release.notify_one();
        }
        let gives_up = async {
            Listing::asked(&gate).await;
            if !down {
                let catalog = &host.core.state.catalog;
                let mut account = host.saved_config();
                account.providers.retain(|it| it.id != "own");
                while catalog.recommended(&account, Asking::Known).await.is_none() {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                tokio::time::pause();
                tokio::time::sleep(std::time::Duration::from_secs(40)).await;
                tokio::time::resume();
                gate.release.notify_one();
            }
        };
        let (thread, ()) = tokio::join!(host.new_thread(true, None), gives_up);
        assert_eq!(thread, *expected, "{known} {down}");
        assert_eq!(host.new_thread(false, Some(&model)).await, theirs);
        host.own.set(&[&model]);
        assert_eq!(host.new_thread(true, None).await, *expected);
    }
}

/// Nor where neither answers at first: without a provider, the default would go
/// to the account if that is back before the server's own provider.
#[tokio::test]
async fn an_account_gets_no_new_thread_where_nobody_answered() {
    let model = Config::default().default_model;
    let host = Served::started_beside_an_account(&model, true).await;
    host.own.set(&[]);
    host.theirs.set(&[]);
    let thread = host.new_thread(true, None).await;
    assert_eq!(thread, format!("own/{model}"));
}

/// Nor in a later outage, where that provider had answered since the start.
#[tokio::test]
async fn an_account_gets_no_new_thread_for_a_later_outage() {
    let model = Config::default().default_model;
    let host = Served::started_beside_an_account(&model, true).await;
    let own = format!("own/{model}");
    assert_eq!(host.new_thread(true, None).await, own);
    host.own.set(&[]);
    let config = host.core.state.config.lock().clone();
    let listed = crate::app::models(&config, &host.core.state.catalog, true).await;
    assert_eq!(listed.unwrap()["errors"][0]["provider"], "own");
    assert_eq!(host.new_thread(true, None).await, own);
}

/// Nor is it known which model new threads were on once the key of its provider
/// was replaced: then they go to the account in an outage, as ever.
#[cfg(unix)]
#[tokio::test]
async fn a_replaced_key_leaves_no_model_to_stay_on() {
    let model = Config::default().default_model;
    let host = Served::started_beside_an_account(&model, true).await;
    let secrets = Arc::new(crate::api_keys::MemorySecrets::default());
    let theirs = json!(host.presets[0].providers[0].id);
    let save = |key: &str| {
        let mut providers = json!(host.saved_config().providers);
        for provider in providers.as_array_mut().unwrap() {
            if provider["id"] != theirs {
                provider["credential"] = json!(format!("token:{key}"));
            }
        }
        let patch = json!({"providers": providers});
        let path = host.config_file();
        crate::config::patch_at_keeping_keys_in(&host.core, secrets.clone(), &path, patch).unwrap();
    };
    save("first");
    let own = format!("own/{model}");
    assert_eq!(host.new_thread(true, None).await, own);
    host.own.set(&[]);
    save("second");
    assert_eq!(host.new_thread(true, None).await, host.their(&model));
}

/// But it gets them once that provider has answered without the model.
#[tokio::test]
async fn an_account_gets_new_threads_after_an_answer_without_the_model() {
    let model = Config::default().default_model;
    let host = Served::started_beside_an_account(&model, true).await;
    host.own.set(&["another"]);
    assert_eq!(host.new_thread(true, None).await, host.their(&model));
}

/// And after a sign-in at a window, which moves them there, once every provider
/// has answered.
#[tokio::test]
async fn an_account_gets_new_threads_after_a_sign_in_at_a_window() {
    let mut host = Served::new(&["own-model"], &["hosted-model"]).await;
    host.set_up(Value::Null).await;
    assert_eq!(host.new_threads().await, [OWN, OWN]);
    host.signs_in_again().await;
    host.host = host.host.restarted().await;
    let theirs = host.their("hosted-model");
    assert_eq!(host.new_threads().await, [&*theirs, &*theirs]);
}

/// The model a server remembers never replaces one that somebody chose since,
/// though only the account serves that: signing in leaves it.
#[tokio::test]
async fn a_default_chosen_since_outlasts_the_remembered_model() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    let mut theirs = json!(host.presets[0].providers[0]);
    theirs["credential"] = json!(format!("session:{}", host.account()));
    host.patch(json!({
        "signIns": {host.account(): stand_in::config(&host.server.issuer)},
        "providers": [theirs, host.own.provider("own")],
    }))
    .await;
    assert_eq!(host.new_threads().await, [OWN, OWN]);
    host.patch(json!({"defaultModel": "hosted-model"})).await;
    let file = host.root.path().join(crate::saved_listing::FILE);
    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        saved["inUse"]["model"], OWN,
        "still remembered when the account signs in"
    );
    host.sign_in().await;
    let config = host.saved_config();
    assert!(config.default_model_explicit);
    assert_eq!(config.default_model, "hosted-model");
    assert_eq!(host.new_threads().await[0], host.their("hosted-model"));
}

/// A server with its own key, where nobody chose a default model, is signed
/// in by a linked desktop: its new threads stay on the model they were on.
/// This goes through what a linked host reaches, so it runs as the program a
/// server runs, which is told by its name.
#[cfg(unix)]
#[tokio::test]
async fn a_linked_server_with_its_own_key_stays_on_its_model() {
    if crate::instance::own_command().is_none() {
        let this = std::env::current_exe().unwrap();
        let beside = tempfile::tempdir_in(this.parent().unwrap()).unwrap();
        let name = crate::flavor::current().installer.daemon_name;
        std::fs::hard_link(&this, beside.path().join(name)).unwrap();
        let path = module_path!().split_once("::").unwrap().1;
        let test = "a_linked_server_with_its_own_key_stays_on_its_model";
        let run = std::process::Command::new(beside.path().join(name))
            .args(["--exact", &format!("{path}::{test}"), "--nocapture"])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&run.stdout);
        let error = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{said}{error}");
        assert!(said.contains("1 passed"), "{said}");
        return;
    }
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    host.set_up(Value::Null).await;
    assert_eq!(host.new_threads().await, [OWN, OWN]);
    let since = host.standing().await["version"].clone();
    let issuer = &host.server.issuer;
    let handed: Op = serde_json::from_value(json!({
        "op": "handoff",
        "account": host.account(),
        "handoff": "first",
        "config": stand_in::config(issuer),
        "explicit": true,
        "since": since,
        "grant": {
            "issuer": issuer,
            "clientId": "river-pilot-test",
            "accessToken": "handed",
            "expiresIn": 3600,
        },
    }))
    .unwrap();
    answer(&host.core, "laptop", handed).await.unwrap();
    let session = host.sign_ins().get(host.account()).unwrap();
    assert!(session.status().ready);
    assert_eq!(host.new_threads().await, [OWN, OWN]);
    assert_eq!(host.standing().await["kept"]["model"], "own-model (OWN)");
}

/// A linked desktop signing a daemon in, as `daemon`, or as a desktop.
impl Served {
    async fn stands(&self, daemon: Option<&str>) -> Value {
        let op = Op::Standing {
            account: self.account().into(),
            issuer: self.server.issuer.clone(),
            client_id: "river-pilot-test".into(),
            explicit: true,
            epoch: None,
            handoff: None,
        };
        answer_as(&self.core, "laptop", op, daemon).await.unwrap()
    }

    async fn hand_over(
        &self,
        daemon: Option<&str>,
        since: &Value,
        explicit: bool,
        config: &SignInConfig,
        preset: Option<&str>,
    ) -> Result<Value> {
        let handed = json!({
            "op": "handoff",
            "account": self.account(),
            "handoff": uuid::Uuid::new_v4().to_string(),
            "config": config,
            "preset": preset,
            "explicit": explicit,
            "since": since,
            "grant": {
                "issuer": config.issuer,
                "clientId": config.client_id,
                "accessToken": "handed",
                "refreshToken": "handed-refresh",
                "expiresIn": 3600,
            },
        });
        answer_as(
            &self.core,
            "laptop",
            serde_json::from_value(handed)?,
            daemon,
        )
        .await
    }
}

const SERVER: Option<&str> = Some("river-pilot-daemon");

/// A linked desktop's sign-in leaves a server's new threads on the model they
/// were on, whether a person asked for it or not, and it says which when it
/// is asked where it stands. A default somebody chose stays as they wrote it,
/// and a server with no model that works gets the account's. A desktop a
/// server signs in changes as it did before.
#[tokio::test]
async fn a_hand_off_keeps_a_server_on_the_model_it_had() {
    for (case, daemon, now, kept) in [
        ("its own", SERVER, "own", true),
        ("chosen", SERVER, "own", false),
        ("none that works", SERVER, "theirs", false),
        ("a desktop", None, "theirs", false),
    ] {
        for explicit in [true, false] {
            let what = format!("{case}, explicit: {explicit}");
            let host = Served::new(&["own-model", "other"], &["hosted-model"]).await;
            let config = stand_in::config(&host.server.issuer);
            let mut theirs = json!(host.presets[0].providers[0]);
            theirs["credential"] = json!(format!("session:{}", host.account()));
            let chosen = (case == "chosen").then_some("own/other");
            let mut own = host.own.provider("own");
            if case == "none that works" {
                own["credential"] = json!("env:RIVER_PILOT_TEST_KEY_THAT_IS_NEVER_SET");
            }
            host.patch(json!({
                "signIns": {host.account(): config},
                "providers": [theirs, own],
                "defaultModel": chosen,
            }))
            .await;
            let session = host.sign_ins().get(host.account()).unwrap();
            let gate = session.gate("adopt:entered");
            let since = host.stands(daemon).await["version"].clone();
            let (handed, ()) = tokio::join!(
                host.hand_over(daemon, &since, explicit, &config, None),
                async {
                    Listing::asked(&gate).await;
                    // Kept before the session can be used at all.
                    let saved = host.saved_config();
                    assert_eq!(saved.default_model_explicit, now == "own", "{what}");
                    gate.release.notify_one();
                }
            );
            let handed = handed.unwrap();
            assert!(session.status().ready, "{what}");
            let model = match (now, chosen) {
                ("own", chosen) => chosen.unwrap_or(OWN).to_owned(),
                _ => host.their("hosted-model"),
            };
            assert_eq!(host.new_threads().await, [&*model, &model], "{what}");
            let said = &host.stands(daemon).await["kept"];
            let expected = json!({
                "model": "own-model (OWN)",
                "command": format!("river-pilot-daemon sign-in default {}", host.account()),
                "shares": host.presets[0].sharing.is_some(),
            });
            let expected = if kept { expected } else { Value::Null };
            assert_eq!(*said, expected, "{what}");
            assert_eq!(handed["kept"], expected, "{what}");

            // Signed in again, there is nothing new to say of it.
            session.sign_out().await.unwrap();
            let since = host.stands(daemon).await["version"].clone();
            let handed = host.hand_over(daemon, &since, true, &config, None).await;
            handed.unwrap();
            assert_eq!(host.new_threads().await, [&*model, &model], "{what}");
            assert_eq!(host.stands(daemon).await["kept"], Value::Null, "{what}");
        }
    }
}

/// A hand-off to a server that was signed out since the linked host asked
/// saves nothing, one that fails later is still said by the next, and a
/// default changed since is no longer said to be kept.
#[tokio::test]
async fn a_hand_off_that_is_over_changes_nothing() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    host.set_up(Value::Null).await;
    let config = stand_in::config(&host.server.issuer);
    let since = host.stands(SERVER).await["version"].clone();
    let session = host.sign_ins().get(host.account()).unwrap();
    session.sign_out().await.unwrap();
    let before = host.config_text();
    let late = host.hand_over(SERVER, &since, true, &config, None).await;
    late.unwrap_err();
    assert_eq!(host.config_text(), before);
    assert!(!session.status().signed_in);

    // So does one that comes while somebody signs in there, or once the
    // account is no longer set up there.
    let since = host.stands(SERVER).await["version"].clone();
    host.begin().await.unwrap();
    let beside = host.hand_over(SERVER, &since, true, &config, None).await;
    beside.unwrap_err();
    assert_eq!(host.config_text(), before);
    host.sign_ins().cancel(host.account(), None).unwrap();
    let set_up = json!(host.saved_config().sign_ins);
    host.patch(json!({"signIns": {host.account(): null}})).await;
    let removed = host.config_text();
    let gone = host.hand_over(SERVER, &since, true, &config, None).await;
    gone.unwrap_err();
    assert_eq!(host.config_text(), removed);
    host.patch(json!({"signIns": set_up})).await;

    // No file can be saved where a folder is.
    std::fs::create_dir(host.session_file()).unwrap();
    let since = host.stands(SERVER).await["version"].clone();
    let failed = host.hand_over(SERVER, &since, true, &config, None).await;
    failed.unwrap_err();
    assert_eq!(host.saved_config().default_model, OWN);
    std::fs::remove_dir(host.session_file()).unwrap();
    let since = host.stands(SERVER).await["version"].clone();
    let handed = host.hand_over(SERVER, &since, true, &config, None).await;
    handed.unwrap();
    assert!(host.stands(SERVER).await["kept"].is_object());
    host.patch(json!({"defaultModel": host.their("hosted-model")}))
        .await;
    assert_eq!(host.stands(SERVER).await["kept"], Value::Null);
}

/// An account a server is not set up for is added after its own providers,
/// and a desktop's before them, as it always was.
#[tokio::test]
async fn a_hand_off_adds_the_account_after_a_server_s_own_providers() {
    let preset = crate::first_run_tests::first_run();
    let config = preset.oauth.as_ref().unwrap();
    for (daemon, first, explicit) in [(SERVER, true, true), (None, false, false)] {
        let host = Served::new(&["own-model"], &["hosted-model"]).await;
        let since = json!(0);
        let handed = host.hand_over(daemon, &since, false, config, Some(&preset.id));
        handed.await.unwrap();
        let saved = host.saved_config();
        assert_eq!(saved.providers.len(), preset.providers.len() + 1);
        assert_eq!(saved.providers[0].id == "own", first, "{daemon:?}");
        assert_eq!(saved.default_model_explicit, explicit, "{daemon:?}");
        assert_eq!(saved.default_model == OWN, explicit, "{daemon:?}");
    }
    // One of no preset brings the server no model to use instead, so there is
    // nothing to say of the one it is on.
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    let config = stand_in::config(&host.server.issuer);
    let since = json!(0);
    let handed = host.hand_over(SERVER, &since, false, &config, None).await;
    assert_eq!(handed.unwrap()["kept"], Value::Null);
    assert_eq!(host.stands(SERVER).await["kept"], Value::Null);
    assert_eq!(host.saved_config().providers.len(), 1);
    assert_eq!(host.new_threads().await, [OWN, OWN]);
}

impl Served {
    /// A linked desktop signs this daemon out, as `daemon` or as a desktop.
    async fn release(&self, daemon: Option<&str>) -> Result<Value> {
        let account = self.account().into();
        answer_as(&self.core, "laptop", Op::Release { account }, daemon).await
    }

    fn signed_in(&self) -> bool {
        let session = self.sign_ins().get(self.account()).unwrap();
        session.status().signed_in
    }

    /// A session of this daemon's own, saved at once.
    async fn signs_in_again(&self) {
        let session = self.sign_ins().get(self.account()).unwrap();
        let grant = json!({
            "issuer": self.server.issuer,
            "clientId": "river-pilot-test",
            "accessToken": "again",
            "expiresIn": 3600,
        });
        let by = json!({"host": "desk", "name": "Desk", "handoff": "again"});
        let grant = serde_json::from_value(grant).unwrap();
        let by = serde_json::from_value(by).unwrap();
        session.adopt(grant, by, true).await.unwrap();
    }
}

/// A desktop that signs a linked server out moves its new threads off the
/// account's model, by the rules a sign-out there follows: only where nothing
/// but the account can have served it, and there is another to use. A desktop
/// that a linked host signs out keeps its default.
#[tokio::test]
async fn a_sign_out_from_a_linked_desktop_moves_new_threads() {
    let their = |host: &Served| host.their("hosted-model");
    for (case, daemon, default, moves) in [
        ("switched to", SERVER, None, true),
        ("named without its provider", SERVER, Some("theirs"), true),
        ("another serves it too", SERVER, Some("chosen"), false),
        ("the server's own", SERVER, Some("own/chosen"), false),
        ("no other model", SERVER, None, false),
        ("settings that do not save", SERVER, None, false),
        ("a desktop", None, None, false),
    ] {
        let theirs = ["hosted-model", "theirs", "chosen"];
        let host = Served::new(&["own-model", "chosen"], &theirs).await;
        host.sign_in().await;
        let default = default.map_or_else(|| their(&host), str::to_owned);
        let mut own = host.own.provider("own");
        if case == "no other model" {
            own["credential"] = json!("env:RIVER_PILOT_TEST_KEY_THAT_IS_NEVER_SET");
        }
        let account = json!(host.saved_config().providers.last().unwrap());
        host.patch(json!({"providers": [account, own], "defaultModel": default}))
            .await;
        let settings = host.config_text();
        if case == "settings that do not save" {
            std::fs::write(host.config_file(), "not [ settings").unwrap();
        }
        host.release(daemon).await.unwrap();
        assert!(!host.signed_in(), "{case}");
        if case == "settings that do not save" {
            std::fs::write(host.config_file(), settings).unwrap();
        }
        let config = host.saved_config();
        assert_eq!(config.default_model_explicit, !moves, "{case}");
        let now = match default.as_str() {
            _ if moves => OWN.to_owned(),
            "chosen" => "own/chosen".to_owned(),
            _ => default,
        };
        assert_eq!(host.new_threads().await[0], now, "{case}");
    }
}

/// A sign-out waits on no provider: the session ends first, whoever asked
/// hears so in time, and new threads move once the provider has answered.
#[tokio::test]
async fn a_sign_out_does_not_wait_for_a_slow_provider() {
    let host = Served::new(&["own-model"], &["hosted-model"]).await;
    host.sign_in().await;
    let theirs = host.their("hosted-model");
    host.patch(json!({"defaultModel": theirs})).await;
    host.never_listed().await;
    let gate = host.own.hold();
    let slow = async {
        Listing::asked(&gate).await;
        assert!(!host.signed_in(), "ended before any provider is asked");
        tokio::time::pause();
    };
    let (released, ()) = tokio::join!(host.release(SERVER), slow);
    tokio::time::resume();
    released.unwrap();
    assert_eq!(host.saved_config().default_model, theirs);
    gate.release.notify_one();
    for _ in 0..1000 {
        if !host.saved_config().default_model_explicit {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(!host.saved_config().default_model_explicit);
    assert_eq!(host.new_threads().await[0], OWN);
}

/// A server that restarted while its own provider hangs, and is then signed
/// out from a desktop, is on that provider's model once it answers. Neither
/// the listing of its start nor the sign-out's own, which both failed, shows
/// that nobody serves a new thread there. Nor does the account count, which
/// may serve the built-in default itself and answered before it was signed out.
#[tokio::test]
async fn a_sign_out_in_an_outage_ends_on_the_server_s_own_model() {
    let built_in = Config::default().default_model;
    for model in ["hosted-model", &built_in] {
        let mut host = Served::new(&["own-model"], &[model]).await;
        host.sign_in().await;
        host.patch(json!({"defaultModel": host.their(model)})).await;
        host.host = host.host.restarted().await;
        let gate = host.own.hold();
        let state = &host.core.state;
        let config = state.config.lock().clone();
        // As the daemon lists at its start, until its budget is over.
        let (over, end) = tokio::sync::oneshot::channel::<()>();
        let end = futures_util::FutureExt::boxed(async move { drop(end.await) });
        let budget = crate::providers::Deadline::Signal(futures_util::FutureExt::shared(end));
        let cached = crate::providers::ListMode::Cached;
        let start = crate::app::list_models_until(&config, &state.catalog, cached, budget);
        let out = async {
            Listing::asked(&gate).await;
            let ended = async {
                while host.signed_in() {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                host.own.set(&[]);
                over.send(()).unwrap();
            };
            tokio::join!(host.release(SERVER), ended).0
        };
        let (listed, out) = tokio::join!(start, out);
        assert_eq!(listed.unwrap()["errors"][0]["provider"], "own");
        out.unwrap();
        assert!(!host.saved_config().default_model_explicit);
        host.own.set(&["own-model"]);
        assert_eq!(host.new_threads().await, [OWN, OWN], "{model}");
    }
}

/// What is done while a sign-out still waits for a slow provider is not
/// undone once that answers: a default set since stays, and so does any once
/// the account was signed in again, even if it is signed out by then. A
/// sign-in that waits for the same answer ends as one made after it.
#[tokio::test]
async fn a_slow_sign_out_undoes_nothing_done_since() {
    for case in ["set since", "signed in", "in and out", "signing in"] {
        let host = Served::new(&["own-model"], &["hosted-model", "other"]).await;
        host.sign_in().await;
        let (theirs, other) = (host.their("hosted-model"), host.their("other"));
        host.patch(json!({"defaultModel": theirs})).await;
        host.never_listed().await;
        let before = host.saved_config();
        let session = host.sign_ins().get(host.account()).unwrap();
        let (epoch, _) = session.sign_out_noting().await.unwrap();
        let gate = host.own.hold();
        let since = async {
            Listing::asked(&gate).await;
            match case {
                "set since" => host.patch(json!({"defaultModel": other})).await,
                "signing in" => {
                    let config = stand_in::config(&host.server.issuer);
                    let since = host.stands(SERVER).await["version"].clone();
                    let handed = host.hand_over(SERVER, &since, true, &config, None);
                    let answers = async { gate.release.notify_one() };
                    tokio::join!(handed, answers).0.unwrap();
                }
                _ => {
                    host.signs_in_again().await;
                    if case == "in and out" {
                        session.sign_out().await.unwrap();
                    }
                }
            }
            gate.release.notify_one();
        };
        let moved = crate::oauth::move_off(&host.core, host.account(), &before, epoch);
        let (moved, ()) = tokio::join!(moved, since);
        moved.unwrap();
        let now = &host.new_threads().await[0];
        if case == "signing in" {
            assert!(host.signed_in());
            assert!([OWN, &theirs].contains(&now.as_str()), "{now}");
        } else {
            let kept = if case == "set since" { &other } else { &theirs };
            assert_eq!(&host.saved_config().default_model, kept, "{case}");
            assert_eq!(now, kept, "{case}");
        }
    }
}

/// Nor is a sign-in undone that is made while the sign-out still tells the
/// service, before it looks at new threads at all.
#[tokio::test]
async fn a_sign_in_while_a_sign_out_tells_the_service_keeps_the_default() {
    for linked in [true, false] {
        let host = Served::new(&["own-model"], &["hosted-model"]).await;
        host.sign_in().await;
        let theirs = host.their("hosted-model");
        host.patch(json!({"defaultModel": theirs})).await;
        let told = Arc::new(tokio::sync::Semaphore::new(0));
        host.server.mock.lock().hold_revoke = Some(told.clone());
        let again = async {
            while host.signed_in() {
                tokio::task::yield_now().await;
            }
            host.signs_in_again().await;
            told.add_permits(10);
        };
        let out = async {
            match linked {
                true => host.release(SERVER).await.unwrap(),
                false => {
                    let out = json!({"moveThreads": true});
                    host.call("sign_in_sign_out", out).await
                }
            }
        };
        tokio::join!(out, again);
        assert_eq!(host.saved_config().default_model, theirs, "{linked}");
        assert_eq!(host.new_threads().await[0], theirs, "{linked}");
    }
}
