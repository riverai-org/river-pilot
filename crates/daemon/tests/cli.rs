#![cfg(unix)]
//! `river-pilot` against a real daemon, as an agent on another machine drives it:
//! the wrapper `cli setup` installs runs the CLI on the River Pilot machine over
//! ssh, and the CLI there reaches a target over ssh through the daemon's
//! bridge. A stub `ssh` runs each remote command here, through bash as a
//! login shell would; a fake model is behind the threads.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    ffi::OsStr,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use common::run;
use river_pilot_daemon::Dirs;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod common;

/// How many `PLEASE-HANG` turns the endpoint has received.
static HANGS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether a `PLEASE-STREAM` turn may finish its reply.
static STREAM_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How many times the endpoint has received a `PLEASE-ASK` turn's call
/// after its question was posted, one that carries no answer: an answer
/// sent from then on is read in a call of its own. One sent before is
/// taken into that call, as an answer that comes while its turn still
/// works is, and the turn replies once for both.
static ASKED_TURNS_WENT_ON: (std::sync::Mutex<usize>, std::sync::Condvar) =
    (std::sync::Mutex::new(0), std::sync::Condvar::new());

/// How many `PLEASE-ASK` turns have gone on past their question so far
/// (`ASKED_TURNS_WENT_ON`).
fn asked_turns_gone_on() -> usize {
    *ASKED_TURNS_WENT_ON.0.lock().expect("asked turns")
}

/// Waits, within the test's bound, until a `PLEASE-ASK` turn went on past
/// its question since `since` turns had (`ASKED_TURNS_WENT_ON`).
fn asked_turn_went_on(since: usize) -> Result<()> {
    let (count, changed) = &ASKED_TURNS_WENT_ON;
    let count = count.lock().expect("asked turns");
    let (count, waited) = changed
        .wait_timeout_while(count, Duration::from_secs(20), |count| *count <= since)
        .expect("asked turns");
    drop(count);
    ensure!(!waited.timed_out(), "the turn that asked never went on");
    Ok(())
}

/// A Responses endpoint, which lists one model, `fixture-model`. A user
/// message with `PLEASE-HANG` never finishes;
/// one with `PLEASE-ASK` asks a question first; one with `PLEASE-STREAM`
/// writes `Half`, and the rest of `Half way.` once `STREAM_ON`; everything
/// else, and the turn after an answer, replies `Done.`.
fn model() -> Result<String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).expect("model listener");
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Some(body) = read_request(&mut stream).await else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
                        .await;
                    return;
                };
                if body == "models" {
                    let listed = json!({"object": "list", "data": [
                        {"id": "fixture-model", "object": "model", "owned_by": "fixture"},
                    ]})
                    .to_string();
                    let _ = stream
                        .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{listed}", listed.len()).as_bytes())
                        .await;
                    return;
                }
                let input = body["input"].as_array().cloned().unwrap_or_default();
                // This turn: what follows the last user message.
                let start = input
                    .iter()
                    .rposition(|item| item["role"] == "user")
                    .unwrap_or_default();
                let answered = input[start..]
                    .iter()
                    .any(|item| item["type"] == "function_call_output");
                let last_user = input.get(start).map(Value::to_string).unwrap_or_default();
                if last_user.contains("PLEASE-HANG") {
                    HANGS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let created = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_hang\"}}\n\n";
                    let _ = stream
                        .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{created}\r\n", created.len()).as_bytes())
                        .await;
                    std::future::pending::<()>().await;
                }
                if last_user.contains("PLEASE-STREAM") {
                    let frame = |event: Value| {
                        let frame = format!(
                            "event: {}\ndata: {event}\n\n",
                            event["type"].as_str().unwrap_or_default()
                        );
                        format!("{:x}\r\n{frame}\r\n", frame.len())
                    };
                    let started = [
                        json!({"type": "response.created", "response": {"id": "resp_stream"}}),
                        json!({"type": "response.output_text.delta", "item_id": "msg_stream", "output_index": 0, "delta": "Half"}),
                    ];
                    let _ = stream
                        .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{}", started.map(frame).concat()).as_bytes())
                        .await;
                    while !STREAM_ON.load(std::sync::atomic::Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    let ended = [
                        json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "message", "id": "msg_stream", "role": "assistant", "content": [{"type": "output_text", "text": "Half way."}]}}),
                        json!({"type": "response.completed", "response": {"id": "resp_stream", "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
                    ];
                    let _ = stream
                        .write_all(format!("{}0\r\n\r\n", ended.map(frame).concat()).as_bytes())
                        .await;
                    return;
                }
                if last_user.contains("PLEASE-ASK") && answered {
                    let (count, changed) = &ASKED_TURNS_WENT_ON;
                    *count.lock().expect("asked turns") += 1;
                    changed.notify_all();
                }
                let output = if last_user.contains("PLEASE-ASK") && !answered {
                    let arguments =
                        json!({"questions": [{"question": "Which one?", "options": ["A", "B"]}]});
                    json!({"type": "function_call", "id": format!("fc_{}", uuid::Uuid::new_v4()), "call_id": format!("call_{}", uuid::Uuid::new_v4()), "name": "ask_question", "arguments": arguments.to_string()})
                } else {
                    json!({"type": "message", "id": format!("msg_{}", uuid::Uuid::new_v4()), "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]})
                };
                let mut sse = String::new();
                for event in [
                    json!({"type": "response.created", "response": {"id": "resp"}}),
                    json!({"type": "response.output_item.done", "output_index": 0, "item": output}),
                    json!({"type": "response.completed", "response": {"id": "resp", "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
                ] {
                    sse.push_str(&format!(
                        "event: {}\ndata: {event}\n\n",
                        event["type"].as_str().unwrap_or_default()
                    ));
                }
                let _ = stream
                    .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}", sse.len()).as_bytes())
                    .await;
            });
        }
    });
    Ok(url)
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Value> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 8192];
    let head = loop {
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    };
    let headers = String::from_utf8_lossy(&request[..head]).to_lowercase();
    // The listing of the models: answered as `"models"`.
    if headers.starts_with("get /v1/models ") {
        return Some(json!("models"));
    }
    if !headers.starts_with("post /v1/responses ") {
        return None;
    }
    let length: usize = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())?;
    while request.len() < head + length {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
    serde_json::from_slice(&request[head..head + length]).ok()
}

/// Runs `river-pilot <args> --json` through the installed wrapper, with `stdin`,
/// and returns its exit code and output.
async fn river_pilot_with(args: &[&str], stdin: &str) -> Result<(i32, Value)> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let stdin = stdin.to_owned();
    let output = tokio::task::spawn_blocking(move || -> Result<_> {
        let home = std::env::var_os("HOME").context("HOME")?;
        let mut child = Command::new(Path::new(&home).join(".local/bin/river-pilot"))
            .args(&args)
            .arg("--json")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("stdin")?
            .write_all(stdin.as_bytes())?;
        Ok(child.wait_with_output()?)
    })
    .await??;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    let code = output.status.code().context("river-pilot was killed")?;
    if value.is_null() {
        eprintln!(
            "river-pilot printed {stdout:?}; stderr {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok((code, value))
}

async fn river_pilot(args: &[&str]) -> Result<(i32, Value)> {
    river_pilot_with(args, "").await
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> Result<bool>) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !done().await? {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

fn listed(threads: &Value, id: &Value) -> Option<Value> {
    threads
        .as_array()?
        .iter()
        .find(|thread| thread["id"] == *id)
        .cloned()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_drives_river_pilot_over_ssh() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let root = home.path();
    let workspace = root.join("workspace");
    let runtime = root.join("run");
    for directory in [&workspace, &runtime, &root.join("config")] {
        fs_err::create_dir_all(directory)?;
    }
    let bin = root.join("bin");
    fs_err::create_dir_all(&bin)?;
    let ssh = bin.join("ssh");
    river_pilot_harness::fixture::executable(
        &ssh,
        format!(
            "#!/bin/sh\n{}for last; do :; done\nexec sh -c \"$last\"\n",
            river_pilot_harness::fixture::SSH_SETTINGS
        ),
    )?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the daemon and the CLI must not touch the user's
    // directories.
    unsafe {
        common::seal(root);
        std::env::set_var("HOME", root);
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", root.join("config"));
        std::env::set_var("RIVER_PILOT_DATA_DIR", root.join("data"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
        std::env::set_var("RIVER_PILOT_SSH", &ssh);
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", bin.display()));
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, root);
    let current = dirs.root.join("daemon/current");
    fs_err::create_dir_all(&current)?;
    std::os::unix::fs::symlink(
        fs_err::canonicalize(env!("CARGO_BIN_EXE_river-pilot-daemon"))?,
        current.join("river-pilot-daemon"),
    )?;
    fs_err::write(
        &dirs.config,
        format!(
            "keepAwake = false\ndefaultWorkspace = {:?}\n[[providers]]\nid = \"fixture\"\napi = \"responses\"\nbaseUrl = {:?}\ncredential = \"token:test-key\"\n",
            workspace.display(),
            model()?
        ),
    )?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };
    until("the daemon's socket", async || Ok(dirs.socket.exists())).await?;

    // `ssh <river-pilot machine> river-pilot-daemon cli setup <river-pilot machine> | sh`, as
    // the skill sets up an agent's machine.
    let script = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .args(["cli", "setup", "box"])
        .output()?;
    ensure!(script.status.success(), "setup: {script:?}");
    let installed = Command::new("sh")
        .arg("-c")
        .arg(OsStr::from_bytes(&script.stdout))
        .output()?;
    ensure!(
        installed.status.success(),
        "the setup script: {installed:?}"
    );

    // With no targets, the CLI there uses its own daemon.
    let (code, hosts) = river_pilot(&["hosts"]).await?;
    ensure!(
        code == 0 && hosts[0]["self"]["id"].is_string(),
        "hosts: {code} {hosts}"
    );

    // From here the CLI there also reaches its daemon as an ssh target, one
    // connection per command.
    let (code, _) = river_pilot(&["target", "add", "box"]).await?;
    ensure!(code == 0, "target add exited {code}");

    // A target that does not answer exits 69, which setup's check relies on.
    let (code, _) = river_pilot(&[
        "target",
        "add",
        "nowhere",
        "--socket",
        "/nonexistent/river-pilot.sock",
    ])
    .await?;
    ensure!(code == 0, "target add exited {code}");
    let (code, _) = river_pilot(&["--target", "nowhere", "hosts"]).await?;
    ensure!(code == 69, "hosts on an unreachable target exited {code}");
    let (code, _) = river_pilot(&["target", "remove", "nowhere"]).await?;
    ensure!(code == 0, "target remove exited {code}");

    // Arguments and stdin reach the CLI there as they were given, through
    // any shell.
    let title = r#"Say "hi" & it's $HOME \done"#;
    let message = format!("{title}\n\tand a tab");
    let new = ["thread", "new", "-", "--wait", "--key", "first"];
    let (code, first) = river_pilot_with(&new, &message).await?;
    ensure!(
        code == 0 && first["reply"] == "Done.",
        "thread new: {code} {first}"
    );
    let thread = first["threadId"].clone();
    let id = thread.as_str().context("threadId")?.to_owned();
    // A retry with the same key is the same thread and request.
    let (code, again) = river_pilot_with(&new, &message).await?;
    ensure!(
        code == 0 && again["threadId"] == thread && again["requestId"] == first["requestId"],
        "a retry made another request: {again}"
    );
    let (_, shown) = river_pilot(&["thread", "show", &id]).await?;
    let sent = shown["messages"].as_array().context("messages")?;
    ensure!(
        sent.iter()
            .filter(|message| message["kind"] == "user")
            .count()
            == 1,
        "the retry sent twice: {shown}"
    );
    ensure!(
        shown["thread"]["title"] == title && sent[0]["text"] == message.as_str(),
        "show: {shown}"
    );
    let multiline = "one\ntwo\tthree 'four'";
    let (code, _) = river_pilot(&["thread", "rename", &id, multiline]).await?;
    ensure!(code == 0, "rename exited {code}");
    let (_, shown) = river_pilot(&["thread", "show", &id]).await?;
    ensure!(
        shown["thread"]["title"] == multiline,
        "a multiline argument: {shown}"
    );

    // Ctrl-O in the full-screen chat lists the models of the open thread's
    // host by the screen's own calls, here from this daemon: a call it
    // refuses, as a parameter `models` does not take, fails the choice.
    let (socket, open) = (dirs.socket.clone(), id.clone());
    let offered = tokio::task::spawn_blocking(move || {
        river_pilot_daemon::client::screen_models(&socket, &open)
    })
    .await??;
    ensure!(
        offered
            .iter()
            .any(|model| model["model"] == "fixture-model"),
        "Ctrl-O listed {offered:?}"
    );

    // A second target at the same daemon: its threads are listed once, and
    // reads across every target ask both.
    let socket = dirs.socket.to_string_lossy().into_owned();
    let (code, _) = river_pilot(&["target", "add", "here", "--socket", &socket]).await?;
    ensure!(code == 0, "target add exited {code}");
    let (_, threads) = river_pilot(&["thread", "list"]).await?;
    let copies = threads.as_array().map_or(0, |threads| {
        threads.iter().filter(|entry| entry["id"] == thread).count()
    });
    ensure!(copies == 1, "a thread listed {copies} times: {threads}");
    let (code, boards) = river_pilot(&["board"]).await?;
    ensure!(
        code == 0 && boards.as_array().is_some_and(|boards| boards.len() == 2),
        "board: {code} {boards}"
    );
    let (code, _) = river_pilot(&["target", "remove", "here"]).await?;
    ensure!(code == 0, "target remove exited {code}");

    // A question exits 2, shows in Needs you, and its answer lets the
    // request finish.
    let (code, asked) =
        river_pilot_with(&["thread", "send", &id, "-", "--wait"], "PLEASE-ASK").await?;
    ensure!(
        code == 2 && asked["question"].is_object(),
        "a question: {code} {asked}"
    );
    let (_, needs) = river_pilot(&["needs"]).await?;
    ensure!(
        needs.as_array().is_some_and(|needs| needs
            .iter()
            .any(|need| need["kind"] == "decision" && need["threadId"] == thread)),
        "Needs you omits the question: {needs}"
    );
    let (code, _) = river_pilot(&["answer", &id, "--choose", "A"]).await?;
    ensure!(code == 0, "answer exited {code}");
    let request = asked["requestId"].as_str().context("requestId")?;
    let (code, waited) = river_pilot(&["thread", "wait", &id, request]).await?;
    ensure!(
        code == 0 && waited["reply"] == "Done.",
        "after the answer: {code} {waited}"
    );

    // A stopped request exits 1: Stop once the model has the turn, since a
    // Stop before the turn reaches it leaves the request queued.
    let hangs = HANGS.load(std::sync::atomic::Ordering::SeqCst);
    let (code, hanging) = river_pilot(&["thread", "send", &id, "PLEASE-HANG"]).await?;
    ensure!(code == 0, "send exited {code}");
    until("the hanging turn", async || {
        Ok(HANGS.load(std::sync::atomic::Ordering::SeqCst) > hangs)
    })
    .await?;
    let (code, _) = river_pilot(&["thread", "stop", &id]).await?;
    ensure!(code == 0, "stop exited {code}");
    let request = hanging["requestId"].as_str().context("requestId")?;
    let (code, stopped) = river_pilot(&["thread", "wait", &id, request]).await?;
    ensure!(
        code == 1 && stopped["outcome"] == "stopped",
        "a stopped request: {code} {stopped}"
    );

    // A thread that acts for the user puts its question on Needs you and
    // goes on; the question is answered there, even once it lost that
    // privilege and retired.
    let (code, decider) = river_pilot(&["thread", "new", "Decide", "--wait"]).await?;
    ensure!(code == 0, "thread new: {code} {decider}");
    let decider = decider["threadId"].as_str().context("threadId")?.to_owned();
    let id_field = format!("id={decider}");
    let (code, _) = river_pilot(&["act", "set_delegate", &id_field, "delegate:=true"]).await?;
    ensure!(code == 0, "set_delegate exited {code}");
    let (code, decided) =
        river_pilot(&["thread", "send", &decider, "PLEASE-ASK", "--wait"]).await?;
    ensure!(
        code == 0,
        "a decision does not hold the request: {code} {decided}"
    );
    let (code, _) = river_pilot(&["thread", "move", &decider, "retired"]).await?;
    ensure!(code != 0, "a thread that acts for the user retired");
    let (code, _) = river_pilot(&["act", "set_delegate", &id_field, "delegate:=false"]).await?;
    ensure!(code == 0, "set_delegate exited {code}");
    let (code, _) = river_pilot(&["thread", "move", &decider, "retired"]).await?;
    ensure!(code == 0, "move exited {code}");
    let waiting = async || -> Result<bool> {
        let (_, needs) = river_pilot(&["needs"]).await?;
        Ok(needs.as_array().is_some_and(|needs| {
            needs
                .iter()
                .any(|need| need["threadId"] == decider && need["question"].is_object())
        }))
    };
    ensure!(
        waiting().await?,
        "Needs you omits the retired thread's decision"
    );
    let (code, _) = river_pilot(&["answer", &decider, "--choose", "B"]).await?;
    ensure!(code == 0, "answering the decision exited {code}");
    ensure!(!waiting().await?, "the answered decision is still waiting");

    // A chat is a thread typed to line by line: the first line starts it,
    // the question it asks is answered by number, and each reply prints
    // once.
    let said = tokio::task::spawn_blocking(|| -> Result<String> {
        use std::io::Read;
        let home = std::env::var_os("HOME").context("HOME")?;
        let mut chat = Command::new(Path::new(&home).join(".local/bin/river-pilot"))
            .arg("chat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut typed = chat.stdin.take().context("stdin")?;
        let mut printed = chat.stdout.take().context("stdout")?;
        let said = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let heard = said.clone();
        let reader = std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(read @ 1..) = printed.read(&mut buffer) {
                let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
                heard.lock().expect("chat output").push_str(&text);
            }
        });
        // Each line is typed once the chat shows what it answers.
        let mut shows = |shown: &str, times: usize| -> Result<()> {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while said.lock().expect("chat output").matches(shown).count() < times {
                if std::time::Instant::now() > deadline {
                    chat.kill()?;
                    anyhow::bail!(
                        "chat never showed {shown:?} {times} times: {}",
                        said.lock().expect("chat output")
                    );
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        };
        shows("> ", 1)?;
        let gone_on = asked_turns_gone_on();
        typed.write_all(b"PLEASE-ASK\n")?;
        shows("number or answer (empty skips)> ", 1)?;
        // The turn that asked goes on past its question before the answer
        // is typed, so each replies: the turn that asked, then the
        // answer's turn.
        asked_turn_went_on(gone_on)?;
        typed.write_all(b"2\n")?;
        shows("Done.", 2)?;
        typed.write_all(b"Thanks\n")?;
        shows("Done.", 3)?;
        // A reply shows as far as the model has written it.
        typed.write_all(b"PLEASE-STREAM\n")?;
        shows("Half", 1)?;
        ensure!(
            !said.lock().expect("chat output").contains("Half way."),
            "the reply was whole before the model wrote it"
        );
        STREAM_ON.store(true, std::sync::atomic::Ordering::SeqCst);
        shows("Half way.", 1)?;
        // Work another client starts while the chat waits at its prompt:
        // the question that then holds the thread is asked there, which the
        // chat finds through the daemon's `waiting` call.
        let thread = said
            .lock()
            .expect("chat output")
            .lines()
            .find_map(|line| {
                let id = line.strip_prefix("> thread ")?.split_whitespace().next()?;
                Some(id.to_owned())
            })
            .context("chat names its thread")?;
        let gone_on = asked_turns_gone_on();
        let sent = Command::new(Path::new(&home).join(".local/bin/river-pilot"))
            .args(["thread", "send", &thread, "PLEASE-ASK"])
            .stdout(Stdio::null())
            .status()?;
        ensure!(sent.success(), "another client's message was refused");
        shows("number or answer (empty skips)> ", 2)?;
        asked_turn_went_on(gone_on)?;
        typed.write_all(b"1\n")?;
        shows("Done.", 5)?;
        drop(typed);
        ensure!(chat.wait()?.success(), "chat failed");
        reader.join().expect("chat output reader");
        let said = said.lock().expect("chat output").clone();
        Ok(said)
    })
    .await??;
    ensure!(
        said.contains("? Which one?")
            && said.contains("2. B")
            && said.matches("Done.").count() == 5
            && said.matches("Half").count() == 1
            && !said.contains("older than this chat"),
        "chat: {said}"
    );
    let chatted = said
        .lines()
        .find_map(|line| line.strip_prefix("> thread ")?.split_whitespace().next())
        .context("chat names its thread")?;
    let (_, shown) = river_pilot(&["thread", "show", chatted, "--messages", "30"]).await?;
    let texts: Vec<&str> = shown["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["kind"] == "user")
        .filter_map(|message| message["text"].as_str())
        .collect();
    ensure!(
        texts.first() == Some(&"PLEASE-ASK") && texts.contains(&"Thanks"),
        "the chat's messages: {shown}"
    );
    ensure!(
        shown["messages"].as_array().is_some_and(|messages| messages
            .iter()
            .any(|message| message["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("answer-")))),
        "the chat's answer: {shown}"
    );

    // The window's other actions, by name, and the thread menu.
    let (code, _) =
        river_pilot(&["act", "set_title", &format!("id={id}"), "title=Renamed"]).await?;
    ensure!(code == 0, "act exited {code}");
    let (_, found) = river_pilot(&["search", "PLEASE-ASK"]).await?;
    ensure!(
        found.to_string().contains(&id),
        "search missed the thread: {found}"
    );
    let (code, _) = river_pilot(&["thread", "move", &id, "retired"]).await?;
    ensure!(code == 0, "move exited {code}");
    let (_, threads) = river_pilot(&["thread", "list"]).await?;
    ensure!(
        listed(&threads, &thread).is_none(),
        "a retired thread is listed: {threads}"
    );

    // A refusal exits 70; a call River Pilot does not know, 69.
    let missing = uuid::Uuid::new_v4();
    let (code, _) = river_pilot(&["act", "set_title", &format!("id={missing}"), "title=x"]).await?;
    ensure!(code == 70, "a refused action exited {code}");
    let (code, _) = river_pilot(&["backend", "no_such_method"]).await?;
    ensure!(code == 69, "an unknown call exited {code}");

    // exec reads stdin only with -i, so a terminal's, which ssh shows as a
    // pipe that never ends, holds nothing up; with -i its bytes go through.
    // Once nothing reads its output, as when the ssh session that ran it
    // closes, it exits and the command ends. A reader that stops partway
    // through its output gets a broken pipe's status too.
    let marks = home.path().join("exec-marks");
    fs_err::create_dir_all(&marks)?;
    let (started, finished) = (marks.join("started"), marks.join("done"));
    let unread = format!(
        "touch {}; (sleep 2; touch {}) & wait",
        started.display(),
        finished.display()
    );
    let (held, piped, gone, cut, quiet) = tokio::task::spawn_blocking(move || -> Result<_> {
        let home = std::env::var_os("HOME").context("HOME")?;
        let river_pilot = || {
            let mut command = Command::new(Path::new(&home).join(".local/bin/river-pilot"));
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            command
        };
        let finish = |mut child: std::process::Child| -> Result<std::process::Output> {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while child.try_wait()?.is_none() {
                if std::time::Instant::now() > deadline {
                    child.kill()?;
                    anyhow::bail!("exec never finished");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(child.wait_with_output()?)
        };
        let mut child = river_pilot()
            .args(["exec", "printf ran"])
            .stdin(Stdio::piped())
            .spawn()?;
        // Held open, as a terminal is.
        let open = child.stdin.take();
        let held = finish(child)?;
        drop(open);
        let mut child = river_pilot()
            .args(["exec", "-i", "cat"])
            .stdin(Stdio::piped())
            .spawn()?;
        child.stdin.take().context("stdin")?.write_all(b"input")?;
        let piped = finish(child)?;
        let mut child = river_pilot()
            .args(["exec", &unread])
            .stdin(Stdio::null())
            .spawn()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !started.exists() {
            ensure!(
                std::time::Instant::now() < deadline,
                "the command never started"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(child.stdout.take());
        let gone = finish(child)?;
        let mut child = river_pilot()
            .args(["exec", "head -c 1000000 /dev/zero"])
            .stdin(Stdio::null())
            .spawn()?;
        let mut out = child.stdout.take().context("stdout")?;
        std::io::Read::read_exact(&mut out, &mut [0u8; 1])?;
        drop(out);
        let cut = finish(child)?;
        // Its note about the timeout goes to a stderr no one reads.
        let mut child = river_pilot()
            .args(["exec", "--timeout", "1", "sleep 5"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()?;
        drop(child.stderr.take());
        let quiet = finish(child)?;
        Ok((held, piped, gone, cut, quiet))
    })
    .await??;
    ensure!(
        held.status.success() && held.stdout == b"ran",
        "exec with a stdin held open: {held:?}"
    );
    ensure!(piped.stdout == b"input", "exec -i: {piped:?}");
    ensure!(
        gone.status.code() == Some(141),
        "exec with no reader: {gone:?}"
    );
    ensure!(
        quiet.status.code() == Some(124),
        "exec timed out with no one reading stderr: {:?}",
        quiet.status
    );
    ensure!(
        cut.status.code() == Some(141),
        "exec whose reader stopped partway: {:?} {}",
        cut.status,
        String::from_utf8_lossy(&cut.stderr)
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    ensure!(
        !finished.exists(),
        "the command ran on after nothing read exec's output"
    );

    // A command ends when the connection that asked for it closes, even
    // with another call sent behind it on the same connection.
    for pipelined in [false, true] {
        let (started, finished) = (
            marks.join(format!("started-{pipelined}")),
            marks.join(format!("done-{pipelined}")),
        );
        let command = format!(
            "touch {}; (sleep 2; touch {}) & wait",
            started.display(),
            finished.display()
        );
        let mut socket = tokio::net::UnixStream::connect(&dirs.socket).await?;
        let mut calls =
            json!({"request": "host_run", "command": command, "timeoutSecs": 60, "id": 1})
                .to_string()
                + "\n";
        if pipelined {
            calls += &(json!({"request": "ping", "id": 2}).to_string() + "\n");
        }
        socket.write_all(calls.as_bytes()).await?;
        until("the command to start", async || Ok(started.exists())).await?;
        drop(socket);
        tokio::time::sleep(Duration::from_secs(3)).await;
        ensure!(
            !finished.exists(),
            "the command ran on after its connection closed (pipelined: {pipelined})"
        );
    }

    daemon.abort();
    Ok(())
}
