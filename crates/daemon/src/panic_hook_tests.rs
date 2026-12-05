//! The daemon's panic hook (`panic_hook`): what it prints, that neither a
//! panic as a thread ends nor one with no memory left to redact it can make
//! it abort the process, that it goes in only once its `Scrub` is there, and
//! that it is the only panic hook anything sets.
//!
//! The hook is process-wide, so a test that installs it does so in a process
//! of its own: this test binary run again for one case of
//! `panic_in_a_process_of_its_own`, whose output the test reads.

use std::{
    any::Any,
    collections::TryReserveError,
    panic::{Location, catch_unwind},
    path::Path,
    process::ExitStatus,
    sync::{OnceLock, mpsc},
};

use river_pilot_core::credentials::{scrub, try_scrub_into};

use crate::panic_hook::{
    DIGITS, NO_MEMORY, NOT_TEXT, PANICKED_AT, Scrub, WITHHELD, decimal, install, install_with, line,
};

/// The case `panic_in_a_process_of_its_own` runs.
const CASE: &str = "RIVER_PILOT_TEST_PANIC_HOOK_CASE";

/// Before where a case's panic comes from, on its stdout.
const FROM: &str = "a panic from ";

/// What a case says once its thread whose thread-local panicked as it was
/// dropped has ended.
const ENDED: &str = "the thread ended";

/// A panic's text with a URL's credentials in its user part and its query.
const SECRET: &str = "cloning https://review:REVIEW_ONLY_SECRET@example.invalid/repo?access_token=QUERY_ONLY_SECRET failed";

/// What every credential in `SECRET` holds.
const CREDENTIAL: &str = "ONLY_SECRET";

/// What a case says once it caught its panic.
#[cfg(target_os = "linux")]
const CAUGHT: &str = "the panic was caught";

/// The line the hook prints for a panic at `location` carrying `payload`,
/// through the `Scrub` in `scrub`, as one string.
fn render(
    location: Option<&Location<'_>>,
    payload: &(dyn Any + Send),
    scrub: &OnceLock<Scrub>,
) -> String {
    let mut digits = [0; DIGITS];
    let mut scrubbed = String::new();
    let pieces = line(location, payload, scrub, &mut digits, &mut scrubbed);
    String::from_utf8(pieces.concat()).unwrap()
}

/// Panics with `payload`, as from where it is called, having said where
/// that is on stdout (`FROM`).
#[track_caller]
fn panic_saying_where(payload: impl Any + Send) -> ! {
    let at = Location::caller();
    println!("{FROM}{}:{}", at.file(), at.line());
    std::panic::panic_any(payload)
}

/// Runs the case `CASE` names in this process, as the tests below run it in
/// a process of its own; nothing without one.
#[test]
#[ignore = "a helper the panic hook's tests run in a process of their own"]
fn panic_in_a_process_of_its_own() {
    match std::env::var(CASE).as_deref() {
        Ok("scrubbed") => scrubbed(),
        Ok("teardown") => teardown(),
        Ok("order") => order(),
        #[cfg(target_os = "linux")]
        Ok("no_memory") => no_memory(),
        _ => {}
    }
}

/// Panics with `SECRET` as a `String`, as a `&str` and in a formatted
/// message, and with a payload that is not text.
fn scrubbed() {
    install();
    let _ = catch_unwind(|| panic_saying_where(SECRET.to_owned()));
    let _ = catch_unwind(|| panic_saying_where(SECRET));
    let _ = catch_unwind(|| panic_saying_where(4_217_u64));
    let _ = catch_unwind(|| panic!("formatted: {SECRET}"));
}

/// Panics as it is dropped, and catches its panic.
struct PanicsAsItDrops;

impl Drop for PanicsAsItDrops {
    fn drop(&mut self) {
        let _ = catch_unwind(|| panic!("dropping a thread-local: {SECRET}"));
    }
}

thread_local! {
    static PANICS_AS_IT_DROPS: PanicsAsItDrops = const { PanicsAsItDrops };
}

/// A thread whose thread-local panics as the thread ends, once every
/// thread-local the thread first used after it is gone.
fn teardown() {
    install();
    std::thread::spawn(|| {
        // Its destructor is registered first, so it runs last: after that of
        // any thread-local first used below, one a hook used included.
        PANICS_AS_IT_DROPS.with(|_| {});
        let _ = catch_unwind(|| panic!("before the thread ends"));
    })
    .join()
    .expect("the thread ended");
    println!("{ENDED}");
}

/// Installs the hook with a `Scrub` whose making panics, and catches it,
/// then panics once the hook is in.
fn order() {
    install_with(|| {
        let _ = catch_unwind(|| panic_saying_where("while the scrub is made"));
        Scrub(try_scrub_into)
    });
    let _ = catch_unwind(|| panic_saying_where(SECRET));
}

/// How much more address space than it has mapped a case that runs out of
/// memory leaves itself while it panics.
#[cfg(target_os = "linux")]
const HEADROOM: u64 = 1 << 20;

/// Panics with `SECRET` and 80 MiB more after it, and catches it, with the
/// process's address space held to what it has mapped and `HEADROOM`: far
/// too little to scrub the message into. The message is longer than glibc's
/// allocator can serve from address space it has already mapped: a
/// thread's arena, which this test runs on, holds at most 64 MiB. So
/// scrubbing it needs a new mapping, which the limit refuses.
#[cfg(target_os = "linux")]
fn no_memory() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    install();
    let mut payload = String::from(SECRET);
    payload.push_str(&" and so on".repeat(8 << 20));
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let mapped: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmSize:"))
        .and_then(|size| size.trim().strip_suffix(" kB"))
        .and_then(|kib| kib.trim().parse().ok())
        .unwrap();
    drop(status);
    let before = getrlimit(Resource::As);
    setrlimit(
        Resource::As,
        Rlimit {
            current: Some(mapped * 1024 + HEADROOM),
            maximum: before.maximum,
        },
    )
    .unwrap();
    let caught = catch_unwind(move || std::panic::panic_any(payload));
    setrlimit(Resource::As, before).unwrap();
    assert!(caught.is_err());
    println!("{CAUGHT}");
}

/// A case run in a process of its own (`run`).
struct Ran {
    status: ExitStatus,
    /// Where each of its panics came from, in order (`FROM`).
    from: Vec<String>,
    stdout: String,
    stderr: String,
}

impl std::fmt::Display for Ran {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?}\nstdout:\n{}\nstderr:\n{}",
            self.status, self.stdout, self.stderr
        )
    }
}

/// Runs `case` in a process of its own.
fn run(case: &str) -> Ran {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "panic_hook_tests::panic_in_a_process_of_its_own",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CASE, case)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    // The test runner prints the test's name without a line end, so the
    // first may follow it on its line.
    let from = stdout
        .lines()
        .filter_map(|line| line.split_once(FROM))
        .map(|(_, at)| at.to_owned())
        .collect();
    Ran {
        status: output.status,
        from,
        stdout,
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// A panic's text reaches stderr only through `credentials::scrub`, after
/// where the panic happened, as a `String`, a `&str` or a formatted
/// message; a payload that is not text, as `NOT_TEXT`. Rust's default hook,
/// which says which thread panicked, prints nothing.
#[test]
fn a_panics_credentials_never_reach_stderr_but_where_it_happened_does() {
    let ran = run("scrubbed");
    assert!(ran.status.success(), "{ran}");
    let scrubbed = scrub(SECRET);
    assert!(!scrubbed.contains(CREDENTIAL), "{scrubbed}");
    assert!(scrubbed.contains("example.invalid/repo"), "{scrubbed}");
    let [owned, borrowed, not_text] = ran.from.as_slice() else {
        panic!("{ran}");
    };
    for at in [owned, borrowed] {
        assert!(
            ran.stderr
                .contains(&format!("{PANICKED_AT}{at}: {scrubbed}\n")),
            "{ran}"
        );
    }
    assert!(
        ran.stderr
            .contains(&format!("{PANICKED_AT}{not_text}: {NOT_TEXT}\n")),
        "{ran}"
    );
    assert!(
        ran.stderr.contains(&format!(": formatted: {scrubbed}\n")),
        "{ran}"
    );
    assert!(!ran.stderr.contains(CREDENTIAL), "{ran}");
    assert!(!ran.stderr.contains("4217"), "{ran}");
    assert!(!ran.stderr.contains("' panicked at"), "{ran}");
}

/// A thread-local that panics as its thread ends, once the thread-locals
/// the thread used after it are gone, is printed like any other panic, and
/// the thread ends as usual: the hook touches no thread-local, so it cannot
/// panic there itself, which would abort the process.
#[test]
fn a_panic_as_a_thread_ends_is_printed_and_does_not_abort() {
    let ran = run("teardown");
    assert!(ran.status.success(), "{ran}");
    assert!(ran.stdout.contains(ENDED), "{ran}");
    let scrubbed = scrub(&format!("dropping a thread-local: {SECRET}"));
    assert!(ran.stderr.contains(&format!(": {scrubbed}\n")), "{ran}");
    assert!(!ran.stderr.contains(CREDENTIAL), "{ran}");
}

/// The hook goes in only once its `Scrub` is there: a panic while the
/// `Scrub` is made is not the hook's to print, and the first panic after it
/// went in is printed scrubbed, not withheld.
#[test]
fn the_scrub_is_filled_before_the_hook_is_installed() {
    let ran = run("order");
    assert!(ran.status.success(), "{ran}");
    let [making, after] = ran.from.as_slice() else {
        panic!("{ran}");
    };
    assert!(
        !ran.stderr.contains(&format!("{PANICKED_AT}{making}:")),
        "{ran}"
    );
    assert!(
        ran.stderr
            .contains(&format!("{PANICKED_AT}{after}: {}\n", scrub(SECRET))),
        "{ran}"
    );
    assert!(!ran.stderr.contains(WITHHELD), "{ran}");
    assert!(!ran.stderr.contains(CREDENTIAL), "{ran}");
}

/// The hook prints a panic's text only through a `Scrub`: one that comes
/// before the `Scrub` is filled, or while it is, is printed as `WITHHELD`,
/// never as it is.
#[test]
fn a_panic_before_or_while_the_scrub_is_filled_is_withheld() {
    let at = Location::caller();
    let payload: Box<dyn Any + Send> = Box::new(SECRET.to_owned());
    let printed = |scrub: &OnceLock<Scrub>| render(Some(at), payload.as_ref(), scrub);
    let withheld = format!("{PANICKED_AT}{}:{}: {WITHHELD}\n", at.file(), at.line());
    let unfilled = OnceLock::new();
    assert_eq!(printed(&unfilled), withheld);
    let filling = OnceLock::new();
    std::thread::scope(|threads| {
        let (entered, entering) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        threads.spawn(|| {
            filling.get_or_init(move || {
                entered.send(()).unwrap();
                // Released, or the test gave up.
                let _ = released.recv();
                Scrub(try_scrub_into)
            });
        });
        entering.recv().unwrap();
        let while_filled = printed(&filling);
        drop(release);
        assert_eq!(while_filled, withheld);
    });
    assert_eq!(
        printed(&filling),
        format!(
            "{PANICKED_AT}{}:{}: {}\n",
            at.file(),
            at.line(),
            scrub(SECRET)
        )
    );
}

/// A `Scrub` with no memory for a panic's text has the hook print where the
/// panic happened and `NO_MEMORY`: never the text, nor what the `Scrub`
/// wrote before it failed.
#[test]
fn a_panic_with_no_memory_to_scrub_it_is_withheld() {
    fn out_of_memory(_: &str, out: &mut String) -> Result<(), TryReserveError> {
        out.push_str("part of it");
        Vec::<u8>::new().try_reserve(usize::MAX)
    }
    let at = Location::caller();
    let failing = OnceLock::from(Scrub(out_of_memory));
    for payload in [
        Box::new(SECRET.to_owned()) as Box<dyn Any + Send>,
        Box::new(SECRET) as Box<dyn Any + Send>,
    ] {
        assert_eq!(
            render(Some(at), payload.as_ref(), &failing),
            format!("{PANICKED_AT}{}:{}: {NO_MEMORY}\n", at.file(), at.line())
        );
    }
}

/// A panic whose text is too long to scrub in the memory the process has
/// left is printed as where it happened and `NO_MEMORY`, and is caught:
/// the hook neither aborts the process, as an allocation that cannot fail
/// would there, nor prints the text.
#[cfg(target_os = "linux")]
#[test]
fn a_panic_too_long_to_redact_in_the_memory_left_is_withheld_and_still_caught() {
    let ran = run("no_memory");
    assert!(ran.status.success(), "{ran}");
    assert!(ran.stdout.contains(CAUGHT), "{ran}");
    let printed: Vec<&str> = ran
        .stderr
        .lines()
        .filter(|line| line.contains(PANICKED_AT))
        .collect();
    let [printed] = printed.as_slice() else {
        panic!("{ran}");
    };
    let number = printed
        .strip_prefix(&format!("{PANICKED_AT}{}:", file!()))
        .and_then(|rest| rest.strip_suffix(&format!(": {NO_MEMORY}")));
    assert!(
        number
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())),
        "{ran}"
    );
    assert!(!ran.stderr.contains(CREDENTIAL), "{ran}");
    assert!(!ran.stderr.contains("and so on"), "{ran}");
}

/// A line number is written in decimal, with no leading zeros.
#[test]
fn a_line_is_written_in_decimal() {
    for number in [0, 7, 10, 305, 1_000_000_000, u32::MAX] {
        let mut digits = [0; DIGITS];
        assert_eq!(decimal(number, &mut digits), number.to_string().as_bytes());
    }
}

/// The daemon's hook is the only panic hook any code here sets, in tests
/// as much as anywhere, and it is installed by the first statement of the
/// `main` of each binary that runs the daemon, `river-pilot-daemon` and the app's
/// `river-pilot`, and nowhere else. A process-wide hook runs on every panic, one
/// as a thread ends included, where one that touches a thread-local aborts
/// the process; nothing takes the hook either.
#[test]
fn no_panic_hook_is_set_but_the_daemons_own() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut hooks = Vec::new();
    let mut installs = Vec::new();
    let mut dirs = vec![root.join("crates"), root.join("apps")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if !name.starts_with('.') && !matches!(name.as_str(), "target" | "node_modules") {
                    dirs.push(path);
                }
                continue;
            }
            if !name.ends_with(".rs") {
                continue;
            }
            let relative = path.strip_prefix(&root).unwrap().display().to_string();
            let text = std::fs::read_to_string(&path).unwrap();
            for line in text.lines() {
                let code = line.split("//").next().unwrap_or("");
                if code.contains(concat!("set", "_hook("))
                    || code.contains(concat!("take", "_hook("))
                {
                    hooks.push((relative.replace('\\', "/"), code.trim().to_owned()));
                }
                if code.contains(concat!("panic_hook::", "install(")) {
                    installs.push(relative.replace('\\', "/"));
                }
            }
        }
    }
    assert_eq!(
        hooks,
        [(
            "crates/daemon/src/panic_hook.rs".to_owned(),
            concat!("std::panic::set", "_hook(Box::new(hook));").to_owned()
        )],
        "a panic hook is set or taken"
    );
    installs.sort();
    let mains = [
        "apps/desktop/src-tauri/src/main.rs",
        "crates/daemon/src/main.rs",
    ];
    assert_eq!(installs, mains, "the daemon's panic hook is installed");
    for main in mains {
        let text = std::fs::read_to_string(root.join(main)).unwrap();
        let first = text
            .lines()
            .skip_while(|line| !line.starts_with("fn main("))
            .skip(1)
            .map(|line| line.split("//").next().unwrap_or("").trim())
            .find(|code| !code.is_empty());
        assert_eq!(
            first,
            Some(concat!("river_pilot_daemon::panic_hook::", "install();")),
            "the first statement of {main}'s main"
        );
    }
}
