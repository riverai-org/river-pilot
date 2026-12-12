//! Lifecycle, authentication, and 30-second idle `UiAutomation` auto-release for the on-device
//! Android accessibility and Unicode clipboard helper (`river-pilot-a11y.dex`).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::AbortHandle;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use super::a11y_tree::{
    ElementSummary, NodeHandle, NormalizedSnapshot, RawCapture, RefTracker, SelectorError,
    SelectorQuery, resolve_selector,
};
use super::adb_client::{
    ADB_SOCKET_TIMEOUT, AdbClient, ReadyWaitError, ShellStream, with_deadline,
};
use super::session::shared_runtime;
use super::{Sdk, is_local_emulator_serial, pid_alive};
use crate::simulator::{Cancel, Error, Result, Screen, canonical_udid};

/// Maximum wait for `app_process` startup and the `RIVER_PILOT_A11Y_READY 1` banner.
pub(crate) const HELPER_START_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum duration for one `tree`, `action`, or `paste` RPC over the abstract socket.
pub(crate) const HELPER_RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// Inactivity window before dropping the warm helper and releasing Android's single `UiAutomation`
/// slot so Espresso / `connectedDebugAndroidTest` runs in `bash` never hit conflicts.
pub(crate) const HELPER_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Host-to-helper request payload limit (`256 KiB`).
pub(crate) const MAX_HELPER_REQUEST_BYTES: usize = 256 * 1024;

/// Helper-to-host response payload limit (`4 MiB`).
pub(crate) const MAX_HELPER_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

pub(crate) const READY_LINE: &str = "RIVER_PILOT_A11Y_READY 1";

const HELPER_DEX: &[u8] = include_bytes!("helper/river-pilot-a11y.dex");

/// 32-byte CSPRNG secret written once to the helper's `stdin` and verified in constant time on
/// every `localabstract:` connection. Zeroized on drop and redacted from `Debug`.
pub(crate) struct HelperSecret([u8; 32]);

impl HelperSecret {
    pub(crate) fn generate() -> Result<Self> {
        let mut bytes = [0u8; 32];
        aws_lc_rs::rand::fill(&mut bytes).map_err(|_| {
            Error::Framework("generating random Android helper secret failed".into())
        })?;
        Ok(Self(bytes))
    }

    pub(crate) fn hex_token(&self) -> Zeroizing<String> {
        Zeroizing::new(hex::encode(self.0))
    }
}

impl fmt::Debug for HelperSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HelperSecret(<redacted>)")
    }
}

impl Drop for HelperSecret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Verified emulator target used to deploy and connect a [`HelperClient`].
#[derive(Debug, Clone)]
pub(crate) struct HelperTarget {
    pub udid: String,
    pub serial: String,
    pub pid: Option<u32>,
    pub adb: AdbClient,
}

impl HelperTarget {
    pub(crate) fn with_sdk_and_serial(
        udid: &str,
        serial: &str,
        pid: Option<u32>,
        sdk: Option<Sdk>,
    ) -> Result<Self> {
        if !is_local_emulator_serial(serial) {
            return Err(Error::Device(format!(
                "refusing non-emulator adb serial {serial:?}"
            )));
        }
        let adb = AdbClient::from_env(sdk)?;
        Ok(Self {
            udid: canonical_udid(udid),
            serial: serial.to_owned(),
            pid,
            adb,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PasteOutcome {
    pub method: String,
    pub verified: bool,
    pub observed_length: usize,
}

/// One live authenticated connection to an on-device `ai.river.pilot.simulator.a11y.Main` process.
pub(crate) struct HelperClient {
    serial: String,
    pid: Option<u32>,
    /// Held open for the helper's lifetime; dropping closes `stdin` so `Main` exits immediately.
    _lifecycle_shell: ShellStream,
    rpc_stream: TcpStream,
    /// Set `true` before frame I/O and cleared only after a complete, valid JSON frame is read,
    /// so transport/framing/timeout errors drop the helper while well-framed `{"ok":false}` replies
    /// preserve the warm connection.
    rpc_broken: bool,
}

impl HelperClient {
    pub(crate) async fn connect(target: &HelperTarget, cancel: &Cancel) -> Result<Self> {
        let client = Self::connect_ephemeral_or_warm(target, cancel).await?;
        remember_target(target);
        Ok(client)
    }

    async fn connect_ephemeral_or_warm(target: &HelperTarget, cancel: &Cancel) -> Result<Self> {
        match Self::connect_once(target, cancel).await {
            Ok(client) => Ok(client),
            Err((true, conflict_err)) => {
                // Another local River Pilot process (e.g. desktop `SimulatorPane` vs. agent daemon)
                // may hold a warm idle `ai.river.pilot.simulator.a11y.Main` helper. Preempt ONLY
                // our own helper class (`SIGTERM` triggers `Main`'s shutdown hook, which waits on
                // `serviceLock` for any in-flight paste to restore the clipboard before calling
                // `UiAutomation.disconnect()`); never touch Espresso or third-party instrumentation.
                if terminate_on_device_helpers(&target.adb, &target.serial, cancel).await? {
                    Self::connect_once(target, cancel)
                        .await
                        .map_err(|(_, err)| err)
                } else {
                    Err(conflict_err)
                }
            }
            Err((false, err)) => Err(err),
        }
    }

    async fn connect_once(
        target: &HelperTarget,
        cancel: &Cancel,
    ) -> std::result::Result<Self, (bool, Error)> {
        cancel.check().map_err(|e| (false, e))?;
        if !is_local_emulator_serial(&target.serial) {
            return Err((
                false,
                Error::Device(format!(
                    "refusing non-emulator adb serial {:?}",
                    target.serial
                )),
            ));
        }
        if let Some(pid) = target.pid
            && !is_target_pid_alive(&target.udid, pid)
        {
            return Err((
                false,
                Error::Device(format!(
                    "Android emulator {} (pid {pid}) exited",
                    target.udid
                )),
            ));
        }

        let dex_path = ensure_dex_deployed(&target.adb, &target.serial, cancel)
            .await
            .map_err(|e| (false, e))?;
        let socket_name = format!("river-pilot-a11y-{}", Uuid::new_v4().simple());
        let secret = HelperSecret::generate().map_err(|e| (false, e))?;
        let token_hex = secret.hex_token();

        let launch_cmd = format!(
            "CLASSPATH='{dex_path}' app_process / ai.river.pilot.simulator.a11y.Main '{socket_name}'"
        );
        let mut shell = target
            .adb
            .open_shell_v2(&target.serial, &launch_cmd, cancel)
            .await
            .map_err(|e| (false, e))?;

        let mut secret_line = Zeroizing::new(String::with_capacity(65));
        secret_line.push_str(&token_hex);
        secret_line.push('\n');
        shell
            .write_stdin(secret_line.as_bytes(), cancel)
            .await
            .map_err(|e| (false, e))?;

        if let Err(wait_err) = shell
            .wait_for_ready_line(READY_LINE, HELPER_START_TIMEOUT, cancel)
            .await
        {
            let is_conflict = matches!(
                &wait_err,
                ReadyWaitError::Exited { stderr, .. }
                    if stderr.contains("already registered") || stderr.contains("UiAutomationService")
            );
            return Err((is_conflict, map_ready_error(&target.udid, wait_err)));
        }

        let mut rpc_stream = target
            .adb
            .connect_abstract(&target.serial, &socket_name, cancel)
            .await
            .map_err(|e| (false, e))?;
        let auth_payload = Zeroizing::new(
            serde_json::to_string(&json!({
                "op": "auth",
                "token": &*token_hex,
            }))
            .map_err(|e| {
                (
                    false,
                    Error::Framework(format!("serializing helper auth request: {e}")),
                )
            })?,
        );
        let reply_raw = exchange_frame(
            &mut rpc_stream,
            auth_payload.as_bytes(),
            HELPER_RPC_TIMEOUT,
            cancel,
        )
        .await
        .map_err(|e| (false, e))?;
        let reply: Value = serde_json::from_slice(&reply_raw).map_err(|err| {
            (
                false,
                Error::Framework(format!("invalid JSON in helper auth reply: {err}")),
            )
        })?;
        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
            let msg = reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("helper rejected authentication");
            return Err((
                false,
                Error::Framework(format!(
                    "Android accessibility helper authentication failed: {msg}"
                )),
            ));
        }

        Ok(Self {
            serial: target.serial.clone(),
            pid: target.pid,
            _lifecycle_shell: shell,
            rpc_stream,
            rpc_broken: false,
        })
    }

    fn matches(&self, target: &HelperTarget) -> bool {
        if self.serial != target.serial || self.pid != target.pid {
            return false;
        }
        if let Some(pid) = self.pid
            && !pid_alive_portable(pid)
        {
            return false;
        }
        true
    }

    pub(crate) async fn ping(&mut self, cancel: &Cancel) -> Result<()> {
        let reply = self.rpc(&json!({"op": "ping"}), cancel).await?;
        ensure_ok(&reply, "ping")
    }

    pub(crate) async fn read_raw_tree(&mut self, cancel: &Cancel) -> Result<RawCapture> {
        let req = br#"{"op":"tree"}"#;
        self.rpc_broken = true;
        let bytes = exchange_frame(&mut self.rpc_stream, req, HELPER_RPC_TIMEOUT, cancel).await?;
        let parsed: RawCapture = serde_json::from_slice(&bytes).map_err(|err| {
            Error::Framework(format!("parsing Android accessibility tree JSON: {err}"))
        })?;
        self.rpc_broken = false;
        if !parsed.ok {
            return Err(Error::Device(parsed.error.unwrap_or_else(|| {
                "Android accessibility tree capture failed".into()
            })));
        }
        Ok(parsed)
    }

    pub(crate) async fn perform_action(
        &mut self,
        node: &NodeHandle,
        action: &str,
        text: Option<&str>,
        cancel: &Cancel,
    ) -> Result<bool> {
        let mut body = json!({
            "op": "action",
            "windowId": node.window_id,
            "nodeIndex": node.raw_node_index,
            "sourceNodeId": node.source_node_id,
            "rid": node.raw_rid.as_deref().unwrap_or(""),
            "action": action,
        });
        if let Some(t) = text {
            body["text"] = Value::String(t.to_owned());
        }
        let reply = self.rpc(&body, cancel).await?;
        ensure_ok(&reply, action)?;
        Ok(reply
            .get("performed")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    pub(crate) async fn paste(
        &mut self,
        text: &str,
        clear: bool,
        target_node: Option<&NodeHandle>,
        cancel: &Cancel,
    ) -> Result<PasteOutcome> {
        let mut body = json!({
            "op": "paste",
            "text": text,
            "clear": clear,
        });
        if let Some(node) = target_node {
            body["windowId"] = json!(node.window_id);
            body["nodeIndex"] = json!(node.raw_node_index);
            body["sourceNodeId"] = json!(node.source_node_id);
            body["rid"] = json!(node.raw_rid.as_deref().unwrap_or(""));
        }
        let reply = self.rpc(&body, cancel).await?;
        ensure_ok(&reply, "paste")?;
        serde_json::from_value(reply).map_err(|err| {
            Error::Framework(format!("parsing Android helper paste response: {err}"))
        })
    }

    /// Sends `{"op":"quit"}` and awaits the helper's `{"ok":true}` acknowledgement (sent only
    /// after `UiAutomation.disconnect()` completes on-device). Propagates timeout, EOF, or helper
    /// errors so explicit `release_a11y` never reports success while teardown is incomplete.
    pub(crate) async fn shutdown_confirmed(mut self, cancel: &Cancel) -> Result<()> {
        let quit = br#"{"op":"quit"}"#;
        let reply_bytes =
            exchange_frame(&mut self.rpc_stream, quit, HELPER_RPC_TIMEOUT, cancel).await?;
        let reply: Value = serde_json::from_slice(&reply_bytes).map_err(|err| {
            Error::Framework(format!("decoding helper quit response JSON: {err}"))
        })?;
        ensure_ok(&reply, "release_a11y")
    }

    pub(crate) async fn shutdown_best_effort(mut self) {
        let quit = br#"{"op":"quit"}"#;
        let _ = exchange_frame(
            &mut self.rpc_stream,
            quit,
            Duration::from_millis(500),
            &Cancel::default(),
        )
        .await;
    }

    async fn rpc(&mut self, request: &Value, cancel: &Cancel) -> Result<Value> {
        let encoded = serde_json::to_vec(request)
            .map_err(|err| Error::Framework(format!("encoding helper request: {err}")))?;
        self.rpc_broken = true;
        let reply_bytes =
            exchange_frame(&mut self.rpc_stream, &encoded, HELPER_RPC_TIMEOUT, cancel).await?;
        let decoded = serde_json::from_slice(&reply_bytes)
            .map_err(|err| Error::Framework(format!("decoding helper response JSON: {err}")))?;
        self.rpc_broken = false;
        Ok(decoded)
    }
}

fn ensure_ok(reply: &Value, op: &str) -> Result<()> {
    if reply.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    let detail = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("helper request failed");
    Err(Error::Device(format!(
        "Android accessibility {op} failed: {detail}"
    )))
}

async fn ensure_dex_deployed(adb: &AdbClient, serial: &str, cancel: &Cancel) -> Result<String> {
    let digest = Sha256::digest(HELPER_DEX);
    let sha12 = &hex::encode(digest)[..12];
    let final_path = format!("/data/local/tmp/river-pilot-a11y-{sha12}.dex");
    let expected_size = u32::try_from(HELPER_DEX.len())
        .map_err(|_| Error::Framework("embedded Android helper .dex exceeds u32".into()))?;

    if let Some(existing_size) = adb.stat_size(serial, &final_path, cancel).await?
        && existing_size == expected_size
    {
        return Ok(final_path);
    }

    // Best-effort sweep of interrupted `.part.` uploads from prior runs.
    let _ = adb
        .exec_shell(
            serial,
            "rm -f /data/local/tmp/river-pilot-a11y-*.part.*",
            ADB_SOCKET_TIMEOUT,
            cancel,
        )
        .await;

    let stage_path = format!(
        "{final_path}.part.{}.{}",
        std::process::id(),
        Uuid::new_v4().simple()
    );
    adb.push_bytes(
        serial,
        &stage_path,
        0o444,
        HELPER_DEX,
        HELPER_START_TIMEOUT,
        cancel,
    )
    .await?;

    let mv_cmd = format!("chmod 0444 '{stage_path}' && mv -f '{stage_path}' '{final_path}'");
    match adb
        .exec_shell(serial, &mv_cmd, ADB_SOCKET_TIMEOUT, cancel)
        .await
    {
        Ok((0, _, _)) => Ok(final_path),
        Ok((code, stdout, stderr)) => {
            let _ = adb
                .exec_shell(
                    serial,
                    &format!("rm -f '{stage_path}'"),
                    ADB_SOCKET_TIMEOUT,
                    &Cancel::default(),
                )
                .await;
            Err(Error::Device(format!(
                "staging Android helper .dex failed (exit {code}): {} {}",
                stdout.trim(),
                stderr.trim()
            )))
        }
        Err(err) => {
            let _ = adb
                .exec_shell(
                    serial,
                    &format!("rm -f '{stage_path}'"),
                    ADB_SOCKET_TIMEOUT,
                    &Cancel::default(),
                )
                .await;
            Err(err)
        }
    }
}

fn map_ready_error(udid: &str, err: ReadyWaitError) -> Error {
    match err {
        ReadyWaitError::Transport(e) => e,
        ReadyWaitError::Timeout { stdout, stderr } => Error::Device(format!(
            "Android accessibility helper on {udid} did not become ready within {}s: {}",
            HELPER_START_TIMEOUT.as_secs(),
            concise_diagnostic(&stdout, &stderr)
        )),
        ReadyWaitError::Exited {
            code,
            stdout,
            stderr,
        } => {
            let combined = format!("{stdout}\n{stderr}");
            if combined.contains("UiAutomationService") || combined.contains("already registered") {
                return Error::Device(format!(
                    "Android UiAutomation on {udid} is currently held by another tool or test \
                     (such as Espresso, connectedDebugAndroidTest, or uiautomator); wait for it \
                     to finish before calling inspect or selector actions"
                ));
            }
            let code_note = code.map_or_else(|| "EOF".into(), |c| format!("exit {c}"));
            Error::Device(format!(
                "Android accessibility helper on {udid} exited during startup ({code_note}): {}",
                concise_diagnostic(&stdout, &stderr)
            ))
        }
    }
}

fn concise_diagnostic(stdout: &str, stderr: &str) -> String {
    let mut lines = Vec::new();
    for line in stderr.lines().chain(stdout.lines()) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("at ") {
            continue;
        }
        lines.push(trimmed);
        if lines.len() >= 4 {
            break;
        }
    }
    if lines.is_empty() {
        "no diagnostic output".to_owned()
    } else {
        lines.join(" | ")
    }
}

async fn write_raw_frame(stream: &mut TcpStream, payload: &[u8]) -> Result<()> {
    if payload.is_empty() || payload.len() > MAX_HELPER_REQUEST_BYTES {
        return Err(Error::Input(format!(
            "Android helper request length {} is out of bounds (1..={MAX_HELPER_REQUEST_BYTES})",
            payload.len()
        )));
    }
    let len = payload.len() as u32;
    stream
        .write_all(&len.to_be_bytes())
        .await
        .map_err(|e| Error::Device(format!("writing helper frame length: {e}")))?;
    stream
        .write_all(payload)
        .await
        .map_err(|e| Error::Device(format!("writing helper frame payload: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| Error::Device(format!("flushing helper frame: {e}")))
}

async fn exchange_frame(
    stream: &mut TcpStream,
    payload: &[u8],
    timeout: Duration,
    cancel: &Cancel,
) -> Result<Vec<u8>> {
    with_deadline(cancel, timeout, "Android helper RPC", async {
        write_raw_frame(stream, payload).await?;
        let mut len_buf = [0u8; 4];
        stream
            .read_exact(&mut len_buf)
            .await
            .map_err(|e| Error::Device(format!("reading helper reply length: {e}")))?;
        let reply_len = u32::from_be_bytes(len_buf) as usize;
        if reply_len == 0 || reply_len > MAX_HELPER_RESPONSE_BYTES {
            return Err(Error::Framework(format!(
                "Android helper reply length {reply_len} is out of bounds (1..={MAX_HELPER_RESPONSE_BYTES})"
            )));
        }
        let mut reply = vec![0u8; reply_len];
        stream
            .read_exact(&mut reply)
            .await
            .map_err(|e| Error::Device(format!("reading helper reply payload: {e}")))?;
        Ok(reply)
    })
    .await
}

fn pid_alive_portable(pid: u32) -> bool {
    pid_alive(pid)
}

type IdleConsentCheck = Arc<dyn Fn() -> Result<()> + Send + Sync>;

struct SlotState {
    client: Option<HelperClient>,
    generation: u64,
    idle_abort: Option<AbortHandle>,
    idle_timeout: Duration,
    consent_check: Option<IdleConsentCheck>,
}

impl Default for SlotState {
    fn default() -> Self {
        Self {
            client: None,
            generation: 0,
            idle_abort: None,
            idle_timeout: HELPER_IDLE_TIMEOUT,
            consent_check: None,
        }
    }
}

pub(crate) struct DeviceHelperSlot {
    state: tokio::sync::Mutex<SlotState>,
    tracker: Mutex<RefTracker>,
}

impl Default for DeviceHelperSlot {
    fn default() -> Self {
        Self {
            state: tokio::sync::Mutex::new(SlotState::default()),
            tracker: Mutex::new(RefTracker::default()),
        }
    }
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestLiveTarget {
    pub target: HelperTarget,
    pub alive: bool,
}

#[cfg(test)]
fn test_live_targets() -> &'static Mutex<HashMap<String, TestLiveTarget>> {
    static LIVE: OnceLock<Mutex<HashMap<String, TestLiveTarget>>> = OnceLock::new();
    LIVE.get_or_init(Mutex::default)
}

#[cfg(test)]
pub(crate) fn set_test_live_target(udid: &str, entry: Option<TestLiveTarget>) {
    let key = canonical_udid(udid);
    let mut guard = test_live_targets().lock();
    if let Some(entry) = entry {
        guard.insert(key, entry);
    } else {
        guard.remove(&key);
    }
}

fn is_target_pid_alive(udid: &str, pid: u32) -> bool {
    #[cfg(test)]
    if let Some(entry) = test_live_targets().lock().get(&canonical_udid(udid)) {
        return entry.alive && entry.target.pid == Some(pid);
    }
    let _ = udid;
    pid_alive_portable(pid)
}

fn resolve_live_target(udid: &str, cancel: &Cancel) -> Option<HelperTarget> {
    let key = canonical_udid(udid);
    #[cfg(test)]
    if let Some(entry) = test_live_targets().lock().get(&key).cloned() {
        return entry.alive.then_some(entry.target);
    }
    super::try_resolve_helper_target(&key, cancel)
}

fn known_targets() -> &'static Mutex<HashMap<String, HelperTarget>> {
    static TARGETS: OnceLock<Mutex<HashMap<String, HelperTarget>>> = OnceLock::new();
    TARGETS.get_or_init(Mutex::default)
}

fn remember_target(target: &HelperTarget) {
    known_targets()
        .lock()
        .insert(canonical_udid(&target.udid), target.clone());
}

/// Re-resolves `cached.udid` against currently running AVDs and verifies that its original
/// emulator process (`pid`) and `emulator-<digits>` serial are still live for that AVD before
/// terminating sibling helpers, preventing serial reuse (AVD A -> AVD B on `emulator-5554`)
/// from ever sending `pkill` to another emulator.
fn revalidate_remembered_target(cached: &HelperTarget, cancel: &Cancel) -> Option<HelperTarget> {
    let pid = cached.pid?;
    if !is_target_pid_alive(&cached.udid, pid) {
        return None;
    }
    let live = resolve_live_target(&cached.udid, cancel)?;
    if live.pid != Some(pid) || live.serial != cached.serial {
        return None;
    }
    is_target_pid_alive(&live.udid, pid).then_some(live)
}

fn lookup_target_for_release(udid: &str, cancel: &Cancel) -> Option<HelperTarget> {
    let key = canonical_udid(udid);
    // Always re-resolve the live running emulator for `udid` rather than trusting a cached
    // serial; evict any stale remembered target whose PID or serial no longer matches.
    let live = resolve_live_target(&key, cancel);
    {
        let mut known = known_targets().lock();
        if let Some(cached) = known.get(&key) {
            let matches_live = live.as_ref().is_some_and(|l| {
                l.pid.is_some() && l.pid == cached.pid && l.serial == cached.serial
            });
            if !matches_live {
                known.remove(&key);
            }
        }
    }
    let live = live?;
    let pid = live.pid?;
    is_target_pid_alive(&key, pid).then_some(live)
}

/// Sends `SIGTERM` strictly to any on-device `ai.river.pilot.simulator.a11y.Main` helper (never
/// Espresso or third-party instrumentation) and waits until it exits and frees `UiAutomation`.
async fn terminate_on_device_helpers(
    adb: &AdbClient,
    serial: &str,
    cancel: &Cancel,
) -> Result<bool> {
    let kill_cmd = "if pkill -TERM -f '[a]pp_process / ai.river.pilot.simulator.a11y.Main ' >/dev/null 2>&1; then echo KILLED; else echo NONE; fi";
    let Ok((_, out, _)) = adb
        .exec_shell(serial, kill_cmd, ADB_SOCKET_TIMEOUT, cancel)
        .await
    else {
        return Ok(false);
    };
    if !out.contains("KILLED") {
        return Ok(false);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1_500);
    loop {
        cancel.check()?;
        let (code, _, _) = adb
            .exec_shell(
                serial,
                "pgrep -f '[a]pp_process / ai.river.pilot.simulator.a11y.Main ' >/dev/null 2>&1",
                ADB_SOCKET_TIMEOUT,
                cancel,
            )
            .await?;
        if code != 0 {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::Device(
                "timed out waiting for sibling Android accessibility helper to release UiAutomation"
                    .into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn slots() -> &'static Mutex<HashMap<String, Arc<DeviceHelperSlot>>> {
    static SLOTS: OnceLock<Mutex<HashMap<String, Arc<DeviceHelperSlot>>>> = OnceLock::new();
    SLOTS.get_or_init(Mutex::default)
}

pub(crate) fn slot_for(udid: &str) -> Arc<DeviceHelperSlot> {
    let key = canonical_udid(udid);
    Arc::clone(slots().lock().entry(key).or_default())
}

#[cfg(test)]
pub(crate) fn set_slot_idle_timeout(udid: &str, timeout: Duration) {
    let slot = slot_for(udid);
    if let Ok(runtime) = shared_runtime() {
        runtime.block_on(async {
            slot.state.lock().await.idle_timeout = timeout;
        });
    }
}

async fn teardown_removed_slot(slot: Arc<DeviceHelperSlot>) {
    let mut guard = slot.state.lock().await;
    if let Some(abort) = guard.idle_abort.take() {
        abort.abort();
    }
    guard.generation = guard.generation.wrapping_add(1);
    if let Some(client) = guard.client.take() {
        client.shutdown_best_effort().await;
    }
}

/// Immediately tears down any warm `HelperClient` (and any sibling-process helper on `udid`) AND
/// clears `@eN` ref state for `udid` (called on `shutdown`, session reset, and per-device consent
/// revocation).
pub(crate) fn forget_device(udid: &str) {
    let key = canonical_udid(udid);
    let slot = slots().lock().remove(&key);
    let remembered = known_targets().lock().remove(&key);
    let cancel = Cancel::default();
    let verified = match remembered {
        Some(ref cached) => revalidate_remembered_target(cached, &cancel),
        None => lookup_target_for_release(&key, &cancel),
    };
    teardown_slots_and_targets_now(slot.into_iter().collect(), verified.into_iter().collect());
}

#[cfg(test)]
pub(crate) fn test_slot_lock() -> &'static parking_lot::ReentrantMutex<()> {
    static LOCK: OnceLock<parking_lot::ReentrantMutex<()>> = OnceLock::new();
    LOCK.get_or_init(parking_lot::ReentrantMutex::default)
}

/// Immediately tears down every retained/idle Android `HelperClient` across all devices (called
/// when global simulator agent access is disabled).
pub(crate) fn forget_all_devices() {
    #[cfg(test)]
    let _serial = test_slot_lock().lock();
    let all_slots: Vec<Arc<DeviceHelperSlot>> = slots().lock().drain().map(|(_, s)| s).collect();
    let all_remembered: Vec<HelperTarget> =
        known_targets().lock().drain().map(|(_, t)| t).collect();
    let cancel = Cancel::default();
    let verified_targets: Vec<HelperTarget> = all_remembered
        .iter()
        .filter_map(|t| revalidate_remembered_target(t, &cancel))
        .collect();
    teardown_slots_and_targets_now(all_slots, verified_targets);
}

fn teardown_slots_and_targets_now(removed: Vec<Arc<DeviceHelperSlot>>, targets: Vec<HelperTarget>) {
    if removed.is_empty() && targets.is_empty() {
        return;
    }
    let Ok(runtime) = shared_runtime() else {
        return;
    };
    let fut = async move {
        for slot in removed {
            teardown_removed_slot(slot).await;
        }
        for t in targets {
            let _ = terminate_on_device_helpers(&t.adb, &t.serial, &Cancel::default()).await;
        }
    };
    if tokio::runtime::Handle::try_current().is_err() {
        runtime.block_on(fut);
    } else {
        runtime.spawn(fut);
    }
}

/// Registers the latest `validate_consent` callback on `udid`'s idle slot so even external disk
/// edits to `simulator-consent.json` tear down a retained warm helper within `<= 200 ms` instead
/// of waiting out the `30 s` idle window.
pub(crate) fn attach_idle_consent_guard(udid: &str, check: IdleConsentCheck) {
    let key = canonical_udid(udid);
    let existing = slots().lock().get(&key).cloned();
    let Some(slot) = existing else {
        return;
    };
    let Ok(runtime) = shared_runtime() else {
        return;
    };
    let fut = async move {
        let mut guard = slot.state.lock().await;
        if guard.client.is_none() {
            return;
        }
        if check().is_err() {
            if let Some(abort) = guard.idle_abort.take() {
                abort.abort();
            }
            guard.generation = guard.generation.wrapping_add(1);
            if let Some(client) = guard.client.take() {
                client.shutdown_best_effort().await;
            }
            return;
        }
        guard.consent_check = Some(check);
        if let Some(abort) = guard.idle_abort.take() {
            abort.abort();
        }
        arm_idle_release(&slot, &mut guard);
    };
    if tokio::runtime::Handle::try_current().is_err() {
        runtime.block_on(fut);
    } else {
        runtime.spawn(fut);
    }
}

/// Releases Android's `UiAutomation` slot on `udid` immediately while keeping `@eN` reference
/// history intact for subsequent calls in the same emulator boot. Returns `true` only once the
/// helper confirms `UiAutomation` teardown completed.
pub(crate) fn release_device(udid: &str, cancel: &Cancel) -> Result<bool> {
    cancel.check()?;
    let runtime = shared_runtime()?;
    let key = canonical_udid(udid);
    let existing_slot = slots().lock().get(&key).cloned();
    runtime.block_on(async {
        let was_in_process = if let Some(slot) = existing_slot {
            let mut guard = tokio::select! {
                biased;
                () = async {
                    loop {
                        if cancel.check().is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                } => return Err(Error::Canceled),
                locked = slot.state.lock() => locked,
            };
            if let Some(abort) = guard.idle_abort.take() {
                abort.abort();
            }
            guard.generation = guard.generation.wrapping_add(1);
            if let Some(client) = guard.client.take() {
                client.shutdown_confirmed(cancel).await?;
                true
            } else {
                false
            }
        } else {
            false
        };
        let was_sibling =
            if !was_in_process && let Some(t) = lookup_target_for_release(&key, cancel) {
                terminate_on_device_helpers(&t.adb, &t.serial, cancel).await?
            } else {
                false
            };
        known_targets().lock().remove(&key);
        Ok(was_in_process || was_sibling)
    })
}

async fn with_slot_client<T>(
    slot: &Arc<DeviceHelperSlot>,
    target: &HelperTarget,
    cancel: &Cancel,
    op: impl AsyncFnOnce(&mut HelperClient, &Mutex<RefTracker>) -> Result<T>,
) -> Result<T> {
    cancel.check()?;
    let mut guard = tokio::select! {
        biased;
        () = async {
            loop {
                if cancel.check().is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        } => return Err(Error::Canceled),
        locked = slot.state.lock() => locked,
    };

    if let Some(abort) = guard.idle_abort.take() {
        abort.abort();
    }
    guard.generation = guard.generation.wrapping_add(1);

    if let Some(existing) = guard.client.take() {
        if existing.matches(target) {
            let mut live = existing;
            if live.ping(cancel).await.is_ok() {
                guard.client = Some(live);
            } else {
                live.shutdown_best_effort().await;
            }
        } else {
            existing.shutdown_best_effort().await;
        }
    }

    if guard.client.is_none() {
        slot.tracker.lock().reset_if_pid_changed(target.pid);
        let connected = HelperClient::connect(target, cancel).await?;
        guard.client = Some(connected);
    }

    let client = guard.client.as_mut().expect("client just connected");
    let outcome = op(client, &slot.tracker).await;

    let broken = guard.client.as_ref().is_some_and(|c| c.rpc_broken);
    if matches!(outcome, Err(Error::Canceled)) || broken {
        // Drop immediately so `_lifecycle_shell` EOF tears down a wedged, timed-out, or canceled
        // helper without waiting on a broken `rpc_stream`. Well-framed `{"ok":false}` application
        // errors leave `rpc_broken == false` and retain the warm `UiAutomation` connection.
        drop(guard.client.take());
    } else {
        arm_idle_release(slot, &mut guard);
    }
    outcome
}

fn arm_idle_release(slot: &Arc<DeviceHelperSlot>, guard: &mut SlotState) {
    let timeout = guard.idle_timeout;
    if timeout.is_zero() {
        if let Some(client) = guard.client.take()
            && let Ok(rt) = shared_runtime()
        {
            rt.spawn(client.shutdown_best_effort());
        }
        return;
    }
    let expected_gen = guard.generation;
    let consent_check = guard.consent_check.clone();
    let weak = Arc::downgrade(slot);
    if let Ok(rt) = shared_runtime() {
        let handle = rt.spawn(async move {
            let deadline = tokio::time::Instant::now() + timeout;
            let poll_step = Duration::from_millis(200);
            loop {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break;
                }
                let wait = (deadline - now).min(poll_step);
                tokio::time::sleep(wait).await;
                if let Some(ref check) = consent_check
                    && check().is_err()
                {
                    break;
                }
            }
            let Some(slot) = weak.upgrade() else {
                return;
            };
            let mut state = slot.state.lock().await;
            if state.generation == expected_gen {
                state.idle_abort = None;
                if let Some(client) = state.client.take() {
                    client.shutdown_best_effort().await;
                }
            }
        });
        guard.idle_abort = Some(handle.abort_handle());
    }
}

/// Validates `expected_hash` against a non-publishing capture (`normalize_for_selector`), so
/// guarded coordinate `tap`, `swipe`, and selector-less `type` calls never advance the caller's
/// `inspect(diff: true)` baseline.
pub(crate) fn verify_interaction_hash_with_target(
    target: &HelperTarget,
    screen: &Screen,
    expected_hash: &str,
    cancel: &Cancel,
) -> Result<()> {
    let expected = expected_hash.trim();
    if expected.is_empty() {
        return Ok(());
    }
    let runtime = shared_runtime()?;
    let slot = slot_for(&target.udid);
    runtime.block_on(with_slot_client(
        &slot,
        target,
        cancel,
        async |client, tracker| {
            let raw = client.read_raw_tree(cancel).await?;
            let snap = tracker
                .lock()
                .normalize_for_selector(&raw, screen, target.pid);
            if snap.interaction_hash != expected {
                return Err(Error::Input(
                    SelectorError::StaleInteraction {
                        expected: expected.to_owned(),
                        actual: snap.interaction_hash.clone(),
                        snapshot: Box::new(snap),
                    }
                    .into_message(),
                ));
            }
            Ok(())
        },
    ))
}

/// Captures and normalizes the current Android accessibility tree on `target`.
#[cfg(test)]
pub(crate) fn inspect_with_target(
    target: &HelperTarget,
    screen: &Screen,
    interactive_only: bool,
    diff: bool,
    query: Option<&str>,
    cancel: &Cancel,
) -> Result<NormalizedSnapshot> {
    inspect_with_target_for_caller(target, screen, "", interactive_only, diff, query, cancel)
}

/// Captures and normalizes the current Android accessibility tree on `target`, maintaining an
/// isolated `inspect(diff: true)` baseline per `caller` (thread ID).
pub(crate) fn inspect_with_target_for_caller(
    target: &HelperTarget,
    screen: &Screen,
    caller: &str,
    interactive_only: bool,
    diff: bool,
    query: Option<&str>,
    cancel: &Cancel,
) -> Result<NormalizedSnapshot> {
    let runtime = shared_runtime()?;
    let slot = slot_for(&target.udid);
    runtime.block_on(with_slot_client(
        &slot,
        target,
        cancel,
        async |client, tracker| {
            let raw = client.read_raw_tree(cancel).await?;
            Ok(tracker.lock().normalize_for_caller(
                &raw,
                screen,
                target.pid,
                caller,
                interactive_only,
                diff,
                query,
            ))
        },
    ))
}

/// Resolves `selector` against a fresh tree on `target`, validates `if_interaction`, and returns
/// the matched [`ElementSummary`] plus whether semantic `ACTION_CLICK` already succeeded when
/// `perform_click` is `true`.
pub(crate) fn resolve_and_optionally_click(
    target: &HelperTarget,
    screen: &Screen,
    selector: &SelectorQuery<'_>,
    perform_click: bool,
    cancel: &Cancel,
) -> Result<(ElementSummary, bool)> {
    let runtime = shared_runtime()?;
    let slot = slot_for(&target.udid);
    runtime.block_on(with_slot_client(
        &slot,
        target,
        cancel,
        async |client, tracker| {
            let raw = client.read_raw_tree(cancel).await?;
            let (snapshot, all_elements) = {
                let mut guard = tracker.lock();
                let snap = guard.normalize_for_selector(&raw, screen, target.pid);
                let all = guard.last_elements().to_vec();
                (snap, all)
            };
            let matched = resolve_selector(selector, &snapshot, &all_elements)
                .map_err(|err| Error::Input(err.into_message()))?;
            let clicked = if perform_click {
                client
                    .perform_action(&matched.target, "click", None, cancel)
                    .await?
            } else {
                false
            };
            Ok((matched, clicked))
        },
    ))
}

/// Pastes UTF-8 `text` into the focused input (or into the input resolved by `selector` when
/// provided) via `ClipboardManager` (`SUPPRESS_CLIPBOARD_OVERLAY`), optionally clearing existing
/// content first.
pub(crate) fn paste_text_with_target(
    target: &HelperTarget,
    screen: &Screen,
    text: &str,
    clear: bool,
    selector: Option<&SelectorQuery<'_>>,
    cancel: &Cancel,
) -> Result<(Option<ElementSummary>, PasteOutcome)> {
    let runtime = shared_runtime()?;
    let slot = slot_for(&target.udid);
    runtime.block_on(with_slot_client(
        &slot,
        target,
        cancel,
        async |client, tracker| {
            let matched = if let Some(sel) = selector {
                let raw = client.read_raw_tree(cancel).await?;
                let (snapshot, all_elements) = {
                    let mut guard = tracker.lock();
                    let snap = guard.normalize_for_selector(&raw, screen, target.pid);
                    let all = guard.last_elements().to_vec();
                    (snap, all)
                };
                Some(
                    resolve_selector(sel, &snapshot, &all_elements)
                        .map_err(|err| Error::Input(err.into_message()))?,
                )
            } else {
                None
            };
            let outcome = client
                .paste(text, clear, matched.as_ref().map(|m| &m.target), cancel)
                .await?;
            Ok((matched, outcome))
        },
    ))
}

/// Pastes UTF-8 `text` into the currently focused field and releases `UiAutomation` immediately
/// on every path (both warm-slot and cold one-shot), so interactive window typing (`Session::text`)
/// never leaves an idle helper retained that could block `connectedDebugAndroidTest` or a sibling
/// process.
pub(crate) fn paste_text_ephemeral(
    target: &HelperTarget,
    text: &str,
    cancel: &Cancel,
) -> Result<PasteOutcome> {
    let runtime = shared_runtime()?;
    let key = canonical_udid(&target.udid);
    let existing_slot = slots().lock().get(&key).cloned();
    runtime.block_on(async {
        if let Some(slot) = existing_slot {
            let mut guard = slot.state.lock().await;
            if let Some(abort) = guard.idle_abort.take() {
                abort.abort();
            }
            guard.generation = guard.generation.wrapping_add(1);
            if let Some(mut warm) = guard.client.take() {
                let usable = warm.matches(target) && warm.ping(cancel).await.is_ok();
                if usable {
                    let res = warm.paste(text, false, None, cancel).await;
                    if warm.rpc_broken || matches!(res, Err(Error::Canceled)) {
                        drop(warm);
                    } else {
                        warm.shutdown_best_effort().await;
                    }
                    known_targets().lock().remove(&key);
                    drop(guard);
                    return res;
                }
                warm.shutdown_best_effort().await;
                drop(guard);
            }
        }
        let mut one_shot = HelperClient::connect_ephemeral_or_warm(target, cancel).await?;
        let res = one_shot.paste(text, false, None, cancel).await;
        if one_shot.rpc_broken || matches!(res, Err(Error::Canceled)) {
            drop(one_shot);
        } else {
            one_shot.shutdown_best_effort().await;
        }
        res
    })
}
