#![cfg(windows)]
//! On Windows a real daemon gives a thread's commands a private temporary
//! directory, in all three variables programs there look at, and one way to
//! write its path works in a command and in a file tool.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use river_pilot_harness::tmpdir;
use serde_json::{Value, json};

const PRINT: &str = r#"Set-Content "$env:TMPDIR\a.txt" kept; "@@$env:TMPDIR|$env:TEMP|$env:TMP@@""#;
/// The file `PRINT` wrote, as a path for `read_file`, and what that returns.
const WRITTEN: (&str, &str) = (r"$env:TMPDIR\a.txt", "1|kept");

/// What `PRINT` printed, in `text`, which may quote the command as well.
fn printed(text: &str) -> Option<&str> {
    text.split("@@")
        .find(|part| part.contains('|') && !part.contains('$'))
}

/// A model that runs `PRINT`, reads the file that wrote, sends on what it
/// printed once it read that, and ends the turn.
fn model(outputs: Sender<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = answer(stream, &outputs);
        }
    });
    url
}

fn answer(stream: TcpStream, outputs: &Sender<String>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let (mut line, mut length, mut first) = (String::new(), 0, String::new());
    while reader.read_line(&mut line)? > 2 {
        let lower = line.to_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if first.is_empty() {
            first = lower;
        }
        line.clear();
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let (kind, reply) = if first.starts_with("get ") {
        let models =
            json!({"object": "list", "data": [{"id": "fixture-model", "object": "model"}]});
        ("application/json", models.to_string())
    } else {
        let body: Value = serde_json::from_slice(&body)?;
        ("text/event-stream", turn(&body, outputs))
    };
    write!(
        reader.get_mut(),
        "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    )
}

fn turn(body: &Value, outputs: &Sender<String>) -> String {
    let input = body["input"].as_array().cloned().unwrap_or_default();
    // At once as the call's output, or, when the command takes longer than a
    // turn waits, later in a user message.
    let texts: Vec<&str> = input
        .iter()
        .filter(|item| item["type"] != "function_call")
        .flat_map(|item| {
            let parts = item["content"].as_array().into_iter().flatten();
            parts.map(|part| &part["text"]).chain([&item["output"]])
        })
        .filter_map(|text| text.as_str())
        .collect();
    let output = texts.iter().find(|text| printed(text).is_some());
    let offers_tools = body["tools"]
        .as_array()
        .is_some_and(|tools| !tools.is_empty());
    let called = |name: &str| input.iter().any(|item| item["name"] == name);
    if let Some(output) = output
        && texts.iter().any(|text| text.contains(WRITTEN.1))
    {
        let _ = outputs.send((*output).to_owned());
    }
    let call = |id: &str, name: &str, arguments: Value| {
        json!({"type": "function_call", "id": format!("fc_{id}"), "call_id": format!("call_{id}"),
            "name": name, "arguments": arguments.to_string()})
    };
    let item = if offers_tools && !called("bash") {
        call("1", "bash", json!({"command": PRINT}))
    } else if offers_tools && output.is_some() && !called("read_file") {
        call("2", "read_file", json!({"path": WRITTEN.0}))
    } else {
        json!({"type": "message", "id": format!("msg_{}", input.len()), "role": "assistant",
            "content": [{"type": "output_text", "text": "Done."}]})
    };
    [
        json!({"type": "response.created", "response": {"id": "resp"}}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        json!({"type": "response.completed", "response": {"id": "resp",
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
    ]
    .iter()
    .map(|event| {
        format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        )
    })
    .collect()
}

/// Ends the daemon and removes the directory it made in the real temporary
/// directory, however the test ends.
struct Started(Child, PathBuf);

impl Drop for Started {
    fn drop(&mut self) {
        // Asked to stop first: it then ends what it started. A process that
        // outlives it keeps this test's output open, and whoever reads that
        // waits for good.
        let mut stop = daemon(&self.1);
        stop.arg("stop")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = stop.spawn().map(ended);
        let _ = self.0.kill();
        let _ = self.0.wait();
        if let Ok(root) = fs_err::read_to_string(self.1.join("data/tmpdir-root")) {
            let _ = fs_err::remove_dir_all(root.trim());
        }
    }
}

fn daemon(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
    command.env("RIVER_PILOT_HOME", home);
    command
}

/// How `child` ended, or `None` once it was stopped for taking a minute.
fn ended(mut child: Child) -> Option<ExitStatus> {
    for _ in 0..600 {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[test]
fn a_threads_commands_get_a_private_temporary_directory() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let (config, work) = (home.join("config"), home.join("work"));
    fs_err::create_dir_all(&config).unwrap();
    fs_err::create_dir_all(&work).unwrap();
    let (sender, outputs) = channel();
    let settings = format!(
        "keepAwake = false\ndefaultWorkspace = '{}'\n[[providers]]\nid = \"fixture\"\napi = \"responses\"\nbaseUrl = \"{}\"\ncredential = \"token:test-key\"\n",
        work.display(),
        model(sender)
    );
    fs_err::write(config.join("config.toml"), settings).unwrap();
    let log = fs_err::File::create(dir.path().join("daemon.log")).unwrap();
    let running = daemon(&home)
        .arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.into_file())
        .spawn()
        .unwrap();
    let _started = Started(running, home.clone());

    let log = || fs_err::read_to_string(dir.path().join("daemon.log")).unwrap_or_default();
    let ask = [
        "cli",
        "thread",
        "new",
        "print it",
        "--model",
        "fixture-model",
        "--key",
        "one",
    ];
    let until = Instant::now() + Duration::from_secs(120);
    let asked = (0..60).take_while(|_| Instant::now() < until).any(|_| {
        std::thread::sleep(Duration::from_secs(1));
        let mut asking = daemon(&home);
        asking.args(ask).arg("--cwd").arg(&work);
        asking
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        ended(asking.spawn().unwrap())
            .unwrap_or_else(|| panic!("the command line never answered: {}", log()))
            .success()
    });
    assert!(asked, "the daemon took no message: {}", log());
    let output = outputs
        .recv_timeout(Duration::from_secs(120))
        .unwrap_or_else(|_| {
            panic!(
                "the command printed nothing, or its file was not read: {}",
                log()
            )
        });

    assert!(!output.contains("could not be made"), "{output}");
    let names: Vec<&str> = printed(&output).unwrap().split('|').collect();
    assert_eq!(names.len(), 3, "{output}");
    let temp = names[0];
    assert!(names.iter().all(|name| *name == temp), "{output}");
    let private = Path::new(temp);
    assert!(private.starts_with(tmpdir::default_parent()), "{output}");
    tmpdir::ensure_private(private).unwrap();
    assert_eq!(
        fs_err::read_to_string(private.join("a.txt"))
            .unwrap()
            .trim(),
        "kept"
    );
}
