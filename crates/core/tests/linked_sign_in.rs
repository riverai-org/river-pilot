//! Two daemons' cores, linked, sign each other in through a stand-in OAuth
//! server that offers token exchange (RFC 8693): the laptop, signed in,
//! signs the VM in with a session of the VM's own, made from the laptop's
//! access token and named for the VM; the VM keeps it as its own sign-in,
//! adding the sign-in it lacked. Then the laptop signs the VM out, the
//! VM's sign-out stands until the person's word, a server that refuses or
//! does not exchange yet is reported on both computers, a host without
//! linked sign-in is never sent one, and a session a host refused or never
//! got is revoked so none is left at the server. A session the server ended
//! on its own is not replaced on its own; a sign-out by hand holds across
//! link-ups and sign-in changes; a failed attempt is made again at the next
//! change; nothing a server wrote about a refusal is kept.

// Changing files is the reset's concern only (`crates/core/clippy.toml`).
#![allow(clippy::disallowed_methods)]

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        fs_err::write(path, bytes)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(windows)]
    {
        use std::io::Write;
        let _ = std::fs::remove_file(path);
        let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()?;
        let mut file = security.create_new_file(path)?;
        file.write_all(bytes)?;
    }
    Ok(())
}

use anyhow::{Result, anyhow, bail, ensure};
use axum::{
    Form, Json, Router,
    extract::State as AxumState,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use parking_lot::Mutex;
use river_pilot_core::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    link,
    linked_sign_in::{self, Kind},
    oauth::SignInConfig,
    peers::{Peer, Session},
    session::{Request, handle_in},
    store::Store,
};
use serde_json::{Value, json};

const EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const ACCESS_TOKEN: &str = "urn:ietf:params:oauth:token-type:access_token";
const ACCOUNT: &str = "stand-in";

/// The stand-in authorization server: every token it issued, by kind, and
/// what it was asked.
#[derive(Default)]
struct Server {
    issued: u32,
    access: Vec<String>,
    refresh: Vec<String>,
    exchanges: Vec<HashMap<String, String>>,
    revoked: Vec<String>,
    /// What an exchange is answered with instead of a session.
    refuse: Option<(u16, &'static str)>,
    /// The metadata is unavailable.
    metadata_down: bool,
    /// Revocations fail.
    revoke_down: bool,
    /// How long the access tokens it issues last, in seconds.
    expires_in: Option<u64>,
}

type Shared = Arc<Mutex<Server>>;

async fn metadata(AxumState((server, base)): AxumState<(Shared, String)>) -> Response {
    if server.lock().metadata_down {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(json!({
        "issuer": format!("{base}/oauth"),
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "grant_types_supported": ["authorization_code", "refresh_token", EXCHANGE],
    }))
    .into_response()
}

/// What the stand-in's error descriptions echo, which no computer may keep.
const LEAKED: &str = "LEAKED-MARKER";

fn issue(server: &mut Server) -> Value {
    server.issued += 1;
    let (access, refresh) = (
        format!("access-{}", server.issued),
        format!("refresh-{}", server.issued),
    );
    server.access.push(access.clone());
    server.refresh.push(refresh.clone());
    json!({
        "access_token": access,
        "token_type": "Bearer",
        "refresh_token": refresh,
        "expires_in": server.expires_in.unwrap_or(900),
    })
}

async fn token(
    AxumState((server, _)): AxumState<(Shared, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let mut server = server.lock();
    let refused =
        |error: &str| (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response();
    match form.get("grant_type").map(String::as_str) {
        Some(EXCHANGE) => {
            server.exchanges.push(form.clone());
            if let Some((status, error)) = server.refuse {
                return (
                    StatusCode::from_u16(status).unwrap(),
                    Json(json!({
                        "error": error,
                        "error_description": format!("the stand-in said no: {LEAKED}"),
                    })),
                )
                    .into_response();
            }
            let subject = form.get("subject_token").cloned().unwrap_or_default();
            if form.get("subject_token_type").map(String::as_str) != Some(ACCESS_TOKEN)
                || !server.access.contains(&subject)
            {
                return refused("invalid_grant");
            }
            let mut answer = issue(&mut server);
            answer["issued_token_type"] = json!(ACCESS_TOKEN);
            Json(answer).into_response()
        }
        Some("refresh_token") => {
            let presented = form.get("refresh_token").cloned().unwrap_or_default();
            if !server.refresh.contains(&presented) || server.revoked.contains(&presented) {
                return refused("invalid_grant");
            }
            Json(issue(&mut server)).into_response()
        }
        _ => refused("unsupported_grant_type"),
    }
}

async fn revoke(
    AxumState((server, _)): AxumState<(Shared, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> StatusCode {
    let mut server = server.lock();
    if server.revoke_down {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    server
        .revoked
        .push(form.get("token").cloned().unwrap_or_default());
    StatusCode::OK
}

async fn stand_in() -> (Shared, String) {
    let server = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/.well-known/oauth-authorization-server/oauth",
            get(metadata),
        )
        .route("/oauth/token", post(token))
        .route("/oauth/revoke", post(revoke))
        .with_state((server.clone(), base.clone()));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (server, format!("{base}/oauth"))
}

/// One end of a link to `to`, as `from` reaches it: every call is answered
/// by `to`'s core as from the linked daemon `from`. `drop` makes the link
/// fail a hand-off: before it reaches `to` (1), after (2), or as a refusal
/// by `to` (3).
struct Wire {
    to: Core,
    from: String,
    capabilities: Vec<String>,
    drop: AtomicU8,
}

impl Session for Wire {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let handoff = matches!(
                &request,
                Request::LinkedSignIn { op }
                    if matches!(op.as_ref(), linked_sign_in::Op::Handoff(handoff) if handoff.grant.is_some())
            );
            if matches!(
                &request,
                Request::LinkedSignIn { op } if matches!(op.as_ref(), linked_sign_in::Op::Standing { .. })
            ) {
                log(&self.to.state.host, STANDING);
            }
            match self.drop.load(Ordering::SeqCst) {
                1 if handoff => bail!("{}the link dropped", link::LINK_ERROR),
                3 if handoff => bail!("the host would not take it"),
                _ => {}
            }
            let answer = handle_in(&self.to, Actor::Peer(self.from.clone()), request, None).await;
            if handoff && self.drop.load(Ordering::SeqCst) == 2 {
                bail!("{}the link dropped", link::LINK_ERROR);
            }
            answer
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"daemon": {"capabilities": self.capabilities}})
    }
}

/// What the daemons here emit and what their links deliver, in order, as
/// (host, what): the signals the test waits on. One test runs in this
/// binary, so one log serves it.
static LOG: LazyLock<Mutex<Vec<(String, String)>>> = LazyLock::new(Mutex::default);

/// Wakes every waiter (`until`) at each entry in `LOG`.
static LOGGED: LazyLock<tokio::sync::watch::Sender<usize>> =
    LazyLock::new(|| tokio::sync::watch::channel(0).0);

/// A link delivering a `standing` question to the host it names.
const STANDING: &str = "standing";

fn log(host: &str, what: &str) {
    let entries = {
        let mut log = LOG.lock();
        log.push((host.to_owned(), what.to_owned()));
        log.len()
    };
    LOGGED.send_replace(entries);
}

fn logged() -> usize {
    LOG.lock().len()
}

/// A daemon with no window: what it emits is logged, which wakes what the
/// test waits on.
struct Logged {
    host: String,
}

impl Events for Logged {
    fn emit(&self, name: &str, _payload: Value) -> Result<()> {
        log(&self.host, name);
        Ok(())
    }
}

fn core(root: &std::path::Path, config: Config) -> Result<Core> {
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "linked".to_owned(),
    };
    let state = Arc::new(State::new(install, Store::open(root)?, config, None)?);
    let events = Arc::new(Logged {
        host: state.host.clone(),
    });
    Ok(Core::new(state, events, Arc::new(NoopPlatform)))
}

fn given(core: &Core, host: &str) -> Option<(Kind, Option<String>)> {
    let summary = core.state.linked_sign_ins.summary();
    let outcome = summary.get(host)?.get(ACCOUNT)?.given.clone()?;
    Some((outcome.kind, outcome.detail))
}

/// Links `a` and `b` both ways, each knowing the other by the given name,
/// both with linked sign-in.
fn link_both(a: &Core, a_name: &str, b: &Core, b_name: &str) -> Result<()> {
    let wire = |to: &Core, from: &Core| {
        Arc::new(Wire {
            to: to.clone(),
            from: from.state.host.clone(),
            capabilities: vec![link::LINKED_SIGN_IN.to_owned()],
            drop: AtomicU8::new(0),
        })
    };
    a.state.peers.register(Arc::new(Peer::new(
        b.state.host.clone(),
        b_name.into(),
        wire(b, a),
    )))?;
    b.state.peers.register(Arc::new(Peer::new(
        a.state.host.clone(),
        a_name.into(),
        wire(a, b),
    )))?;
    Ok(())
}

/// Waits until `done`, looking again at each thing a daemon here emits or
/// a link delivers (`LOG`): what `done` reads changes only with one of
/// them (a sign-in's change, a linked sign-in's record), and each is
/// emitted after the change it reports. Nothing polls; the minute bounds
/// only a hang.
async fn until(what: &str, done: impl Fn() -> bool) -> Result<()> {
    let mut logged = LOGGED.subscribe();
    tokio::time::timeout(Duration::from_secs(60), async {
        while !done() {
            // The sender lives as long as the binary.
            let _ = logged.changed().await;
        }
    })
    .await
    .map_err(|_| anyhow!("waited a minute for {what}"))
}

/// Waits until, past entry `from` of `LOG`, a link delivered `standing` to
/// `asked`, and after that `host` emitted `event`: the record of what that
/// question found.
async fn answered(from: usize, asked: &str, host: &str, event: &str, what: &str) -> Result<()> {
    until(what, || {
        let log = LOG.lock();
        let past = &log[from..];
        past.iter()
            .position(|(to, what)| to == asked && what == STANDING)
            .is_some_and(|at| {
                past[at + 1..]
                    .iter()
                    .any(|(from, name)| from == host && name == event)
            })
    })
    .await
}

fn received(core: &Core, host: &str) -> Option<(Kind, Option<String>)> {
    let summary = core.state.linked_sign_ins.summary();
    let outcome = summary.get(host)?.get(ACCOUNT)?.received.clone()?;
    Some((outcome.kind, outcome.detail))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_in_daemon_signs_its_linked_host_in_with_a_session_of_its_own() -> Result<()> {
    let home = tempfile::tempdir()?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the VM's settings file must not be the user's, nor
    // a profile's the shell running the tests names.
    unsafe {
        river_pilot_harness::fixture::unset_profile();
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", home.path().join("config"));
    }
    assert_eq!(
        river_pilot_core::config::directory(),
        home.path().join("config"),
        "the config directory is not the test's own"
    );
    fs_err::create_dir_all(home.path().join("config"))?;
    let (server, issuer) = stand_in().await;
    let sign_in = SignInConfig {
        name: "Stand-in".into(),
        issuer: issuer.clone(),
        client_id: "river-pilot".into(),
        ..SignInConfig::default()
    };

    // The laptop is signed in; the VM has never heard of the sign-in.
    let laptop_root = home.path().join("laptop");
    fs_err::create_dir_all(laptop_root.join("sign-ins"))?;
    let seeded = issue(&mut server.lock());
    let saved = laptop_root.join("sign-ins").join(format!("{ACCOUNT}.json"));
    write_private_file(
        &saved,
        &serde_json::to_vec(&json!({
            "issuer": issuer,
            "client_id": "river-pilot",
            "access_token": seeded["access_token"],
            "refresh_token": seeded["refresh_token"],
            "expires_at": u64::MAX / 2,
        }))?,
    )?;
    let laptop = core(
        &laptop_root,
        Config {
            sign_ins: [(ACCOUNT.to_owned(), sign_in.clone())].into(),
            keep_awake: false,
            ..Config::default()
        },
    )?;
    let vm_root = home.path().join("vm");
    fs_err::create_dir_all(&vm_root)?;
    let vm = core(
        &vm_root,
        Config {
            keep_awake: false,
            ..Config::default()
        },
    )?;
    ensure!(laptop.state.sign_ins.get(ACCOUNT)?.status().ready);
    let (laptop_id, vm_id) = (laptop.state.host.clone(), vm.state.host.clone());
    let capabilities = vec![link::LINKED_SIGN_IN.to_owned()];
    let to_vm = Arc::new(Wire {
        to: vm.clone(),
        from: laptop_id.clone(),
        capabilities: capabilities.clone(),
        drop: AtomicU8::new(0),
    });
    laptop.state.peers.register(Arc::new(Peer::new(
        vm_id.clone(),
        "vm-1".into(),
        to_vm.clone(),
    )))?;
    vm.state.peers.register(Arc::new(Peer::new(
        laptop_id.clone(),
        "Laptop".into(),
        Arc::new(Wire {
            to: laptop.clone(),
            from: vm_id.clone(),
            capabilities,
            drop: AtomicU8::new(0),
        }),
    )))?;

    // Linked: the VM is signed in, by the laptop, with its own session.
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, false).await?;
    let status = vm.state.sign_ins.get(ACCOUNT)?.status();
    ensure!(status.ready, "the VM is not signed in: {status:?}");
    ensure!(
        status.signed_in_by.as_deref() == Some("Laptop"),
        "{status:?}"
    );
    ensure!(
        vm.state.config.lock().sign_ins.get(ACCOUNT) == Some(&sign_in),
        "the VM did not add the sign-in"
    );
    let written = fs_err::read_to_string(home.path().join("config/config.toml"))?;
    ensure!(written.contains("[signIns.stand-in]"), "{written}");
    {
        let server = server.lock();
        ensure!(server.exchanges.len() == 1, "{:?}", server.exchanges);
        let asked = &server.exchanges[0];
        ensure!(asked["subject_token"] == seeded["access_token"].as_str().unwrap());
        ensure!(asked["device_name"] == "vm-1");
    }
    let vm_saved = vm_root.join("sign-ins").join(format!("{ACCOUNT}.json"));
    #[cfg(unix)]
    ensure!(std::fs::metadata(&vm_saved)?.permissions().mode() & 0o777 == 0o600);
    #[cfg(windows)]
    {
        let file = std::fs::File::open(&vm_saved)?;
        river_pilot_installer::ipc::UserOnlySecurity::verify_file_owner_only(&file, &vm_saved)?;
    }
    let vm_session: Value = serde_json::from_slice(&fs_err::read(&vm_saved)?)?;
    ensure!(vm_session["access_token"] != seeded["access_token"]);
    ensure!(vm_session["refresh_token"] != seeded["refresh_token"]);
    let laptop_session: Value = serde_json::from_slice(&fs_err::read(&saved)?)?;
    ensure!(
        laptop_session["access_token"] == seeded["access_token"],
        "the laptop's own session changed"
    );
    ensure!(
        !fs_err::read_to_string(&saved)?.contains(vm_session["refresh_token"].as_str().unwrap()),
        "the laptop kept the VM's session"
    );
    ensure!(given(&laptop, &vm_id) == Some((Kind::SignedIn, None)));
    ensure!(received(&vm, &laptop_id) == Some((Kind::SignedIn, None)));

    // Linked again: it has a working session, so nothing more is made.
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, false).await?;
    ensure!(server.lock().exchanges.len() == 1);
    ensure!(given(&laptop, &vm_id) == Some((Kind::SignedIn, None)));
    // The VM offers the laptop nothing: it works.
    linked_sign_in::offer(&vm, &laptop_id, ACCOUNT, false).await?;
    ensure!(server.lock().exchanges.len() == 1);

    // Signed out from the laptop: revoked at the server, and the VM is not
    // signed in again on its own, only on the person's word.
    linked_sign_in::release(&laptop, &vm_id, ACCOUNT).await?;
    ensure!(!vm.state.sign_ins.get(ACCOUNT)?.status().signed_in);
    ensure!(
        server
            .lock()
            .revoked
            .contains(&vm_session["refresh_token"].as_str().unwrap().to_owned()),
        "the VM's session was not revoked"
    );
    ensure!(matches!(given(&laptop, &vm_id), Some((Kind::SignedOut, _))));
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, false).await?;
    ensure!(server.lock().exchanges.len() == 1);
    ensure!(matches!(given(&laptop, &vm_id), Some((Kind::SignedOut, _))));
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    ensure!(vm.state.sign_ins.get(ACCOUNT)?.status().ready);
    ensure!(server.lock().exchanges.len() == 2);

    // The VM's session ends at the server: the next attempt replaces it.
    vm.state.sign_ins.get(ACCOUNT)?.sign_out().await?;
    let reason = |core: &Core, host: &str| given(core, host).and_then(|(_, detail)| detail);
    for (answer, kind) in [
        ((400, "invalid_grant"), Kind::Failed),
        ((400, "unsupported_grant_type"), Kind::NotYet),
    ] {
        server.lock().refuse = Some(answer);
        linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
        ensure!(
            given(&laptop, &vm_id).map(|(kind, _)| kind) == Some(kind),
            "{answer:?}: {:?}",
            given(&laptop, &vm_id)
        );
        // The VM shows it too, naming the laptop.
        let shown = received(&vm, &laptop_id);
        ensure!(
            matches!(&shown, Some((Kind::Failed, Some(detail))) if !detail.is_empty()),
            "{answer:?}: {shown:?}"
        );
        ensure!(!vm.state.sign_ins.get(ACCOUNT)?.status().signed_in);
    }
    ensure!(reason(&laptop, &vm_id).is_some());
    server.lock().refuse = None;

    // The VM refuses what it is handed: that session is revoked at once.
    to_vm.drop.store(3, Ordering::SeqCst);
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    let made = server.lock().refresh.last().cloned().unwrap();
    ensure!(
        server.lock().revoked.contains(&made),
        "a refused session was kept"
    );
    ensure!(matches!(given(&laptop, &vm_id), Some((Kind::Failed, _))));
    // The link drops before the hand-off reaches the VM: the next attempt
    // finds the VM without it and revokes it, then signs the VM in.
    to_vm.drop.store(1, Ordering::SeqCst);
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    let lost = server.lock().refresh.last().cloned().unwrap();
    ensure!(!server.lock().revoked.contains(&lost));
    to_vm.drop.store(0, Ordering::SeqCst);
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    ensure!(
        server.lock().revoked.contains(&lost),
        "a lost session was kept"
    );
    ensure!(vm.state.sign_ins.get(ACCOUNT)?.status().ready);
    // The link drops after the VM kept it: the next attempt finds it kept.
    vm.state.sign_ins.get(ACCOUNT)?.sign_out().await?;
    to_vm.drop.store(2, Ordering::SeqCst);
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    let kept = server.lock().refresh.last().cloned().unwrap();
    to_vm.drop.store(0, Ordering::SeqCst);
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, false).await?;
    ensure!(
        !server.lock().revoked.contains(&kept),
        "a kept session was revoked"
    );
    ensure!(given(&laptop, &vm_id) == Some((Kind::SignedIn, None)));

    // What a server wrote about a refusal is kept by neither computer.
    for core in [&laptop, &vm] {
        let shown = serde_json::to_string(&linked_sign_in::summary(core))?;
        ensure!(!shown.contains(LEAKED), "{shown}");
    }

    // The server ends the VM's session on its own, as an admin's Revoke
    // does, while the laptop's goes on: the laptop does not replace it, so
    // the revocation holds, and says so; the person's word replaces it.
    let vm_session: Value = serde_json::from_slice(&fs_err::read(&vm_saved)?)?;
    let vm_access = vm_session["access_token"].as_str().unwrap().to_owned();
    server
        .lock()
        .revoked
        .push(vm_session["refresh_token"].as_str().unwrap().to_owned());
    let vm_sign_in = vm.state.sign_ins.get(ACCOUNT)?;
    ensure!(
        river_pilot_harness::SessionAuth::credentials(&vm_sign_in, Some(&vm_access))
            .await
            .is_err()
    );
    ensure!(vm_sign_in.status().requires_reauth);
    let before = server.lock().exchanges.len();
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, false).await?;
    ensure!(server.lock().exchanges.len() == before);
    ensure!(
        given(&laptop, &vm_id) == Some((Kind::Ended, None)),
        "{:?}",
        given(&laptop, &vm_id)
    );
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    ensure!(vm_sign_in.status().ready);

    // Signed out by hand on the VM: neither the next link-up nor a change
    // of the laptop's own sign-in signs it in again.
    vm_sign_in.sign_out().await?;
    linked_sign_in::start(&laptop);
    let before = server.lock().exchanges.len();
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, false).await?;
    ensure!(matches!(given(&laptop, &vm_id), Some((Kind::SignedOut, _))));
    let laptop_sign_in = laptop.state.sign_ins.get(ACCOUNT)?;
    let laptop_access = serde_json::from_slice::<Value>(&fs_err::read(&saved)?)?["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    // A renewal is a change of the laptop's sign-in: it asks the VM again,
    // and records what it found. The VM is the only host linked to the
    // laptop here, and its attempts for a host run one at a time, so what
    // the laptop emits first after the question is that question's record.
    let mark = logged();
    river_pilot_harness::SessionAuth::credentials(&laptop_sign_in, Some(&laptop_access)).await?;
    answered(
        mark,
        &vm_id,
        &laptop.state.host,
        linked_sign_in::EVENT,
        "the laptop to look at the VM again",
    )
    .await?;
    ensure!(matches!(given(&laptop, &vm_id), Some((Kind::SignedOut, _))));
    ensure!(server.lock().exchanges.len() == before);
    ensure!(!vm_sign_in.status().signed_in);

    // An attempt that failed is made again at the next change of the
    // laptop's sign-in, without a new link: here for a host set up for the
    // sign-in that never signed in. (These cores share one settings file,
    // so it is set up in its own settings rather than added.)
    let box_root = home.path().join("box");
    fs_err::create_dir_all(&box_root)?;
    let fresh = core(
        &box_root,
        Config {
            sign_ins: [(ACCOUNT.to_owned(), sign_in.clone())].into(),
            keep_awake: false,
            ..Config::default()
        },
    )?;
    let box_id = fresh.state.host.clone();
    link_both(&laptop, "Laptop", &fresh, "box")?;
    server.lock().refuse = Some((400, "invalid_grant"));
    linked_sign_in::offer(&laptop, &box_id, ACCOUNT, false).await?;
    ensure!(matches!(given(&laptop, &box_id), Some((Kind::Failed, _))));
    server.lock().refuse = None;
    // A change while the failure's wait runs is not lost: it is tried
    // once the wait ends, with nothing else happening.
    let laptop_access = serde_json::from_slice::<Value>(&fs_err::read(&saved)?)?["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    river_pilot_harness::SessionAuth::credentials(&laptop_sign_in, Some(&laptop_access)).await?;
    until("the box to be signed in", || {
        fresh
            .state
            .sign_ins
            .get(ACCOUNT)
            .is_ok_and(|session| session.status().ready)
    })
    .await?;
    // The laptop records it once the box has answered, just after.
    until("the laptop to record the box signed in", || {
        given(&laptop, &box_id) == Some((Kind::SignedIn, None))
    })
    .await?;

    // A server that cannot be asked whether it exchanges: the host it was
    // for hears so too, naming the computer that tried.
    let desk_root = home.path().join("desk");
    fs_err::create_dir_all(desk_root.join("sign-ins"))?;
    let desk_seed = issue(&mut server.lock());
    let desk_saved = desk_root.join("sign-ins").join(format!("{ACCOUNT}.json"));
    write_private_file(
        &desk_saved,
        &serde_json::to_vec(&json!({
            "issuer": issuer,
            "client_id": "river-pilot",
            "access_token": desk_seed["access_token"],
            "refresh_token": desk_seed["refresh_token"],
            "expires_at": 4_102_444_800_u64,
        }))?,
    )?;
    let desk = core(
        &desk_root,
        Config {
            sign_ins: [(ACCOUNT.to_owned(), sign_in.clone())].into(),
            keep_awake: false,
            ..Config::default()
        },
    )?;
    let desk_id = desk.state.host.clone();
    link_both(&desk, "Desk", &vm, "vm-1")?;
    server.lock().metadata_down = true;
    linked_sign_in::offer(&desk, &vm_id, ACCOUNT, true).await?;
    server.lock().metadata_down = false;
    ensure!(matches!(
        given(&desk, &vm_id),
        Some((Kind::Failed, Some(_)))
    ));
    ensure!(
        matches!(received(&vm, &desk_id), Some((Kind::Failed, Some(_)))),
        "{:?}",
        received(&vm, &desk_id)
    );

    // A session the server cannot be told to end yet stays shown, whatever
    // happens since, until it is ended.
    let cleanup = |core: &Core, host: &str| {
        core.state
            .linked_sign_ins
            .summary()
            .get(host)
            .and_then(|accounts| accounts.get(ACCOUNT))
            .and_then(|entry| entry.cleanup.clone())
    };
    vm_sign_in.sign_out().await?;
    server.lock().revoke_down = true;
    to_vm.drop.store(3, Ordering::SeqCst);
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    to_vm.drop.store(0, Ordering::SeqCst);
    let unended = server.lock().refresh.last().cloned().unwrap();
    ensure!(
        cleanup(&laptop, &vm_id).is_some(),
        "the session left was not shown"
    );
    // A later attempt signs the VM in; what is left to end is still shown.
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    ensure!(vm_sign_in.status().ready);
    ensure!(given(&laptop, &vm_id) == Some((Kind::SignedIn, None)));
    ensure!(cleanup(&laptop, &vm_id).is_some(), "a later success hid it");
    // The server takes revocations again: the next attempt ends it.
    server.lock().revoke_down = false;
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, false).await?;
    ensure!(
        server.lock().revoked.contains(&unended),
        "it was never ended"
    );
    ensure!(cleanup(&laptop, &vm_id).is_none());

    // A sign-in whose tokens last less than the margin renews at every
    // exchange, and every renewal is a change of it: a server that keeps
    // refusing is asked again after a growing wait, never in a loop.
    let exchanges_for = |host: &str| {
        server
            .lock()
            .exchanges
            .iter()
            .filter(|asked| asked.get("device_name").map(String::as_str) == Some(host))
            .count()
    };
    let cabin_root = home.path().join("cabin");
    fs_err::create_dir_all(&cabin_root)?;
    let cabin = core(
        &cabin_root,
        Config {
            sign_ins: [(ACCOUNT.to_owned(), sign_in.clone())].into(),
            keep_awake: false,
            ..Config::default()
        },
    )?;
    link_both(&laptop, "Laptop", &cabin, "cabin")?;
    server.lock().expires_in = Some(30);
    server.lock().refuse = Some((400, "invalid_grant"));
    let laptop_access = serde_json::from_slice::<Value>(&fs_err::read(&saved)?)?["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    // Renewed now to a token that lasts 30 s: from here every exchange
    // renews first.
    river_pilot_harness::SessionAuth::credentials(&laptop_sign_in, Some(&laptop_access)).await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let made = exchanges_for("cabin");
    ensure!(made >= 1, "the cabin was never tried");
    ensure!(made <= 3, "{made} attempts in 3 s");
    ensure!(!cabin.state.sign_ins.get(ACCOUNT)?.status().signed_in);
    server.lock().refuse = None;
    server.lock().expires_in = None;

    // A host from before linked sign-in is never sent one.
    let older_root = home.path().join("older");
    fs_err::create_dir_all(&older_root)?;
    let older = core(&older_root, Config::default())?;
    let older_id = older.state.host.clone();
    laptop.state.peers.register(Arc::new(Peer::new(
        older_id.clone(),
        "old-box".into(),
        Arc::new(Wire {
            to: older.clone(),
            from: laptop_id.clone(),
            capabilities: Vec::new(),
            drop: AtomicU8::new(0),
        }),
    )))?;
    let before = server.lock().exchanges.len();
    linked_sign_in::offer(&laptop, &older_id, ACCOUNT, false).await?;
    ensure!(given(&laptop, &older_id) == Some((Kind::Older, None)));
    ensure!(server.lock().exchanges.len() == before);
    ensure!(older.state.sign_ins.get(ACCOUNT).is_err());

    // Only a linked daemon may hand a daemon a session, or sign it out.
    linked_sign_in::offer(&laptop, &vm_id, ACCOUNT, true).await?;
    ensure!(vm.state.sign_ins.get(ACCOUNT)?.status().ready);
    let refused = handle_in(
        &vm,
        Actor::User,
        Request::LinkedSignIn {
            op: Box::new(linked_sign_in::Op::Release {
                account: ACCOUNT.into(),
            }),
        },
        None,
    )
    .await;
    ensure!(refused.is_err());
    ensure!(vm.state.sign_ins.get(ACCOUNT)?.status().ready);
    Ok(())
}
