use std::sync::Arc;

use anyhow::Result;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    model::{Status, Workspace},
    queue::{Delivery, RequestOrigin},
    stop_all_tests::{ModelServer, core_with_model, until},
    store::Store,
};

fn thread(store: &mut Store) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    store.create(
        &id,
        "Process samples",
        Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn memory_reads_this_daemon_and_its_machines_ram_and_swap() -> Result<()> {
    let memory = crate::process::memory()?;
    let machine = &memory.machine;
    assert!(memory.now.rss_bytes > 1_000_000);
    assert!(memory.now.rss_bytes < machine.total_bytes);
    assert!(
        machine.total_bytes > 0 && machine.available_bytes <= machine.total_bytes,
        "{machine:?}"
    );
    assert!(machine.swap_total_bytes >= machine.swap_free_bytes);
    assert_eq!(
        memory.now.swap_bytes.is_some(),
        cfg!(target_os = "linux"),
        "only Linux reports a process's swap"
    );
    assert_eq!(
        memory.now.footprint_bytes.is_some(),
        cfg!(target_os = "macos"),
        "only macOS reports a physical footprint"
    );
    if let Some(footprint) = memory.now.footprint_bytes {
        assert!(
            footprint > 1_000_000 && footprint < machine.total_bytes + machine.swap_total_bytes,
            "{footprint} bytes"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn a_proc_field_in_kilobytes_reads_as_bytes() -> Result<()> {
    assert_eq!(
        crate::process::kilobytes("VmRSS:\t  2048 kB\nVmSwap:\t     3 kB\n", "VmSwap")?,
        3 * 1024
    );
    assert!(crate::process::kilobytes("VmRSS:\t2048 kB\n", "VmSwap").is_err());
    Ok(())
}

#[test]
fn the_sample_tick_trims_after_growth_or_a_release() {
    let floor = Some(3 << 30);
    assert!(
        crate::process::trims(3 << 30, floor, true),
        "a release frees heap without RSS growing"
    );
    assert!(crate::process::trims(
        (3 << 30) + crate::process::TRIM_ABOVE + 1,
        floor,
        false
    ));
    assert!(!crate::process::trims(
        (3 << 30) + (100 << 20),
        floor,
        false
    ));
    assert!(
        !crate::process::trims(3 << 30, None, false),
        "the first tick sets the floor"
    );
}

/// The daemon's tick returns freed heap and never records process samples.
#[tokio::test]
async fn the_tick_trims_heap_and_records_no_process_samples() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (mut floor, mut freed) = (None, 0);
    crate::process::tick(&core, &mut floor, &mut freed).await;
    let rows: i64 = core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM process_samples",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(rows, 0, "no process samples are recorded");
    assert!(floor.is_some(), "the tick ran, and left its trim floor");
    Ok(())
}

/// A Responses endpoint answering each call with `answer N`, keeping each
/// request's input as text.
fn answering_model() -> Result<(ModelServer, Arc<Mutex<Vec<String>>>)> {
    let inputs = Arc::new(Mutex::new(Vec::new()));
    let seen = inputs.clone();
    let server = ModelServer::start("answering-model", move |mut stream| {
        let seen = seen.clone();
        async move {
            let mut request = Vec::new();
            let mut buffer = [0u8; 8192];
            let head = loop {
                if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    break end + 4;
                }
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            };
            let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while request.len() < head + length {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            }
            if !request.starts_with(b"POST /v1/responses ") {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                return;
            }
            let body: Value = serde_json::from_slice(&request[head..]).unwrap_or_default();
            let number = {
                let mut seen = seen.lock();
                seen.push(body["input"].to_string());
                seen.len()
            };
            let events = [
                json!({"type":"response.output_item.done","item":{
                    "type":"message","id":format!("msg_{number}"),"role":"assistant",
                    "content":[{"type":"output_text","text":format!("answer {number}")}]}}),
                json!({"type":"response.completed","response":{"id":format!("resp_{number}"),"output":[],
                    "usage":{"input_tokens":10,"output_tokens":1,"total_tokens":11}}}),
            ];
            let body: String = events
                .iter()
                .map(|event| {
                    format!(
                        "event: {}\ndata: {event}\n\n",
                        event["type"].as_str().unwrap_or("")
                    )
                })
                .collect();
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
        }
    })?;
    Ok((server, inputs))
}

async fn ask(
    core: &crate::app::Core,
    id: &str,
    text: &str,
    calls: usize,
    inputs: &Mutex<Vec<String>>,
) -> Result<()> {
    let (_, delivered) = crate::queue::submit(
        core,
        id,
        text.into(),
        Vec::new(),
        Vec::new(),
        Delivery::Queue,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(id),
    )?;
    tokio::time::timeout(std::time::Duration::from_secs(15), delivered).await???;
    until("the turn to end", || {
        Ok(inputs.lock().len() == calls
            && core.state.store.lock().thread(id)?.status == Status::Idle)
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_session_releases_its_history_and_its_next_turn_reads_it_back() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, inputs) = answering_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = thread(&mut core.state.store.lock())?;
    crate::agent::RELEASE_AFTER_FOR
        .lock()
        .insert(id.clone(), std::time::Duration::from_millis(50));
    let freed = core.state.agent.histories_freed();
    ask(&core, &id, "first question", 1, &inputs).await?;
    until("the idle session to release its history", || {
        Ok(core.state.agent.histories_freed() > freed)
    })
    .await?;

    ask(&core, &id, "second question", 2, &inputs).await?;
    let second = inputs.lock()[1].clone();
    for said in ["first question", "answer 1", "second question"] {
        assert!(
            second.contains(said),
            "the second turn's request lacks {said}: {second}"
        );
    }
    assert!(
        core.state.agent.histories_freed() > freed,
        "the reload does not undo the count, so the sample tick still trims after the release"
    );
    core.state.agent.shutdown();
    Ok(())
}
