//! Persistent line-delimited JSON runner over `river_pilot_core::simulator::tool::run_authorized`,
//! used by `scripts/bench-android-simulator.py` to execute `Operation` calls in-process against
//! both a baseline `river-pilot-core` worktree and the candidate `river-pilot-core` worktree.

use std::io::{self, BufRead, Write};
use std::time::Instant;

use river_pilot_core::simulator::permissions::{set_agent_tools_enabled, set_device_allowed};
use river_pilot_core::simulator::tool::{Operation, run_authorized};
use serde_json::{Value, json};

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().to_path_buf();
    set_agent_tools_enabled(&root, true)?;

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let op: Operation = match serde_json::from_str(trimmed) {
            Ok(parsed) => parsed,
            Err(err) => {
                writeln!(
                    stdout,
                    "{}",
                    json!({"ok": false, "ms": 0.0, "error": format!("parse error: {err}")})
                )?;
                stdout.flush()?;
                continue;
            }
        };
        if let Some(udid) = op.udid() {
            let _ = set_device_allowed(&root, udid, true);
        }
        let started = Instant::now();
        let outcome = run_authorized(op, root.clone(), "bench-thread".into(), || Ok(())).await;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let reply: Value = match outcome {
            Ok(val) => json!({"ok": true, "ms": ms, "result": val}),
            Err(err) => json!({"ok": false, "ms": ms, "error": format!("{err:#}")}),
        };
        writeln!(stdout, "{reply}")?;
        stdout.flush()?;
    }
    Ok(())
}
