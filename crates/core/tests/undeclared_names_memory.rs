//! A daemon keeps nothing of the names it refuses: a backend method or
//! workflow operation no table declares is refused, and logged, with no
//! memory of the names (`session::refuse_undeclared`), so a linked host
//! sending any number of them leaves the heap as it was.
//!
//! A counting allocator measures this binary's heap, so it holds this one
//! test alone: another test running beside it would count too.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::Result;
use river_pilot_core::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    session::{Request, handle_in},
    store::Store,
};
use serde_json::{Value, json};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to `System` unchanged; the counter only adds up
// the sizes it hands out and takes back.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            LIVE.fetch_add(layout.size(), Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

struct Silent;

impl Events for Silent {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

/// Distinct names refused, of 4 KiB each: over 80 MB, were any kept.
const NAMES: usize = 20_000;

/// Sends a linked host's call of the `i`th name, a backend method or a
/// workflow operation by turns, and checks it is refused as unknown.
async fn refuse(core: &Core, i: usize, padding: &str) {
    let name = format!("refused_{i}_{padding}");
    let (request, refusal) = if i.is_multiple_of(2) {
        (
            Request::Backend {
                method: name.clone(),
                params: Value::Null,
            },
            format!("Unknown backend operation: {name}"),
        )
    } else {
        (
            Request::Workflow {
                thread_id: "no-such-thread".into(),
                operation: name.clone(),
                input: Some(json!({})),
            },
            format!("Unknown River Pilot operation: {name}"),
        )
    };
    match handle_in(core, Actor::Peer("linked".into()), request, None).await {
        Ok(answer) => panic!("{i} was answered, with {answer}"),
        Err(error) => assert_eq!(format!("{error:#}"), refusal),
    }
}

#[tokio::test]
async fn refusing_twenty_thousand_names_keeps_none_of_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    // SAFETY: this binary holds this one test, and its runtime one thread:
    // nothing else reads the environment yet.
    unsafe {
        river_pilot_harness::fixture::unset_profile();
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", root.path().join("config"));
    }
    let config = Config {
        providers: Vec::new(),
        keep_awake: false,
        ..Config::default()
    };
    let install = Install {
        root: root.path().into(),
        resource_dir: root.path().into(),
        system_config_dir: root.path().into(),
        version: "undeclared-names".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        Store::open(root.path())?,
        config,
        None,
    )?);
    let core = Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform));
    let padding = "x".repeat(4096);
    // Whatever the first refusals set up once is in place before measuring.
    for i in 0..100 {
        refuse(&core, NAMES + i, &padding).await;
    }
    let before = LIVE.load(Ordering::Relaxed);
    for i in 0..NAMES {
        refuse(&core, i, &padding).await;
    }
    let grown = LIVE.load(Ordering::Relaxed).saturating_sub(before);
    eprintln!("the heap grew {grown} bytes over {NAMES} refused names");
    assert!(
        grown < 1 << 20,
        "the heap grew {grown} bytes over {NAMES} refused names"
    );
    Ok(())
}
