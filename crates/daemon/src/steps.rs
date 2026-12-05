use std::{
    io::{IsTerminal, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use anyhow::Result;
use indicatif::{ProgressBar, ProgressState, ProgressStyle};
use parking_lot::Mutex;
use serde::Serialize;
use tracing::debug;

use crate::ssh::Progress;

/// How often a step without a terminal reports that it is still waiting.
const HEARTBEAT: Duration = Duration::from_secs(10);

/// The numbered, timed steps of a River Pilot CLI command, on stderr. On a
/// terminal each step is one redrawn line, a spinner or a byte bar, that
/// shows what it waits on and for how long, and collapses to `✓ [n/N] …
/// in 6.1s` when done. Elsewhere nothing is redrawn: each step prints a
/// line when it starts and when it ends, a transfer at most one line per
/// tenth, and a step that is still waiting one line every 10 s. In a window
/// (`Steps::view`) every change goes to a callback as the list of steps.
/// Shared by reference with transfer callbacks, so it locks internally.
pub struct Steps {
    inner: Arc<Inner>,
}

/// A clock a test sets: it stands still until `advance`, and steps on it
/// have no heartbeat thread, so how long a step takes on the system's clock
/// adds no line.
#[derive(Clone, Debug)]
pub struct TestClock(Arc<Mutex<Instant>>);

impl Default for TestClock {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }
}

impl TestClock {
    /// Moves the clock on by `by`.
    pub fn advance(&self, by: Duration) {
        *self.0.lock() += by;
    }

    fn now(&self) -> Instant {
        *self.0.lock()
    }
}

struct Inner {
    total: usize,
    started: Instant,
    output: Output,
    opener: Option<PathBuf>,
    /// The test's clock; the system's when `None`.
    clock: Option<TestClock>,
    state: Mutex<State>,
}

enum Output {
    Terminal,
    Plain(Mutex<Box<dyn Write + Send>>),
    /// A window's: each change goes to the callback as every step's
    /// `StepView`, and nothing is printed.
    View(Show),
}

/// Takes every step's `StepView` each time one changes.
pub type Show = Box<dyn Fn(&[StepView]) + Send + Sync>;

/// One step as a window shows it (`Steps::view`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepView {
    /// What the step does, as the CLI's line for it says.
    pub label: String,
    pub state: StepState,
    /// What it is doing or waiting on right now, while it runs.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// The Tailscale SSH check it waits on: someone approves it at this URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Bytes sent of `size`, while it transfers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// How it ended, as the CLI's closing line for it says, without the time.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// How long it took, once it ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub millis: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// Not begun yet.
    #[default]
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Default)]
struct State {
    done: usize,
    label: String,
    detail: String,
    step_started: Option<Instant>,
    bar: Option<ProgressBar>,
    /// The Tailscale SSH check URL the current step waits on.
    check: Option<String>,
    opened: Vec<String>,
    transfer: Option<Transfer>,
    last_line: Option<Instant>,
    /// Every step so far and those still to come, for a window.
    views: Vec<StepView>,
}

struct Transfer {
    started: Instant,
    first: u64,
    sent: u64,
    total: u64,
    tenths: u64,
}

impl Steps {
    /// Steps on stderr, redrawn when stderr is a terminal. A Tailscale SSH
    /// check's URL opens in the default browser unless `RIVER_PILOT_NO_BROWSER`
    /// is set.
    pub fn new(total: usize) -> Self {
        let output = if std::io::stderr().is_terminal() {
            Output::Terminal
        } else {
            Output::Plain(Mutex::new(Box::new(std::io::stderr())))
        };
        Self::with(total, output, default_opener(), None)
    }

    /// Steps written to `out` without redraws, with `opener` run on each
    /// Tailscale SSH check URL.
    pub fn plain(total: usize, out: Box<dyn Write + Send>, opener: Option<PathBuf>) -> Self {
        Self::with(total, Output::Plain(Mutex::new(out)), opener, None)
    }

    /// `plain` on `clock`, which a test sets: every time the steps print is
    /// read from it, and no thread writes heartbeats, so the lines are the
    /// same however long each step takes.
    pub fn plain_on(
        total: usize,
        out: Box<dyn Write + Send>,
        opener: Option<PathBuf>,
        clock: TestClock,
    ) -> Self {
        Self::with(total, Output::Plain(Mutex::new(out)), opener, Some(clock))
    }

    /// Steps a window shows: `show` gets every step's `StepView` on each
    /// change, those in `planned` listed as pending until they begin. A
    /// transfer changes the view once per whole percent. Nothing opens a
    /// Tailscale SSH check's URL: the window does, from the step's `check`.
    pub fn view(total: usize, planned: &[String], show: Show) -> Self {
        let steps = Self::with(total, Output::View(show), None, None);
        steps.inner.state.lock().views = planned
            .iter()
            .map(|label| StepView {
                label: label.clone(),
                ..StepView::default()
            })
            .collect();
        steps
    }

    fn with(
        total: usize,
        output: Output,
        opener: Option<PathBuf>,
        clock: Option<TestClock>,
    ) -> Self {
        let inner = Arc::new(Inner {
            total,
            started: clock.as_ref().map_or_else(Instant::now, TestClock::now),
            output,
            opener,
            clock,
            state: Mutex::new(State::default()),
        });
        if matches!(inner.output, Output::Plain(_)) && inner.clock.is_none() {
            let weak = Arc::downgrade(&inner);
            let spawned = std::thread::Builder::new()
                .name("river-pilot-steps-heartbeat".to_owned())
                .spawn(move || heartbeat(&weak));
            if let Err(error) = spawned {
                debug!("starting the step heartbeat: {error}");
            }
        }
        Self { inner }
    }

    /// Runs `work` as the next step: shows `label` while it runs, then
    /// collapses to `summary` of its result with the elapsed time.
    pub async fn step<T, F>(
        &self,
        label: &str,
        work: F,
        summary: impl FnOnce(&T) -> String,
    ) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>>,
    {
        self.begin(label);
        let result = work.await;
        match &result {
            Ok(value) => self.end(&summary(value)),
            Err(_) => self.fail(),
        }
        result
    }

    fn begin(&self, label: &str) {
        let inner = &self.inner;
        let mut state = inner.state.lock();
        state.done += 1;
        state.label = label.to_owned();
        state.detail.clear();
        state.check = None;
        state.transfer = None;
        state.step_started = Some(inner.now());
        let prefix = format!("[{}/{}]", state.done, inner.total);
        match &inner.output {
            Output::Terminal => {
                let bar = ProgressBar::new_spinner();
                bar.set_style(spinner_style());
                bar.set_prefix(prefix);
                bar.set_message(label.to_owned());
                bar.enable_steady_tick(Duration::from_millis(80));
                state.bar = Some(bar);
            }
            Output::Plain(_) => inner.line(&mut state, &format!("{prefix} {label}")),
            Output::View(_) => {
                let at = state.done - 1;
                if state.views.len() <= at {
                    state.views.resize_with(at + 1, StepView::default);
                }
                state.views[at] = StepView {
                    label: label.to_owned(),
                    state: StepState::Running,
                    ..StepView::default()
                };
                inner.show(&state);
            }
        }
    }

    /// What the current step is doing or waiting on right now.
    pub fn detail(&self, text: &str) {
        let mut state = self.inner.state.lock();
        state.detail = text.to_owned();
        if let Some(bar) = &state.bar {
            bar.set_message(format!("{} · {text}", state.label));
        }
        if let Some(view) = state.current() {
            view.detail = text.to_owned();
            self.inner.show(&state);
        }
    }

    /// A line that stays on screen above the current step.
    pub fn note(&self, text: &str) {
        let mut state = self.inner.state.lock();
        let line = format!("[{}/{}] {text}", state.done, self.inner.total);
        self.inner.line(&mut state, &line);
        // A window shows a note as what the step is doing now.
        if let Some(view) = state.current() {
            view.detail = text.to_owned();
            self.inner.show(&state);
        }
    }

    /// Feeds the current step's byte bar.
    pub fn transfer(&self, sent: u64, total: u64) {
        let inner = &self.inner;
        let mut state = inner.state.lock();
        let now = inner.now();
        let transfer = state.transfer.get_or_insert(Transfer {
            started: now,
            first: sent,
            sent,
            total,
            tenths: tenths(sent, total),
        });
        transfer.sent = sent;
        transfer.total = total;
        match &inner.output {
            Output::Terminal => {
                if let Some(bar) = &state.bar {
                    if bar.length() != Some(total) {
                        bar.set_style(bar_style());
                        bar.set_message(state.label.clone());
                        bar.set_length(total);
                    }
                    bar.set_position(sent);
                }
            }
            Output::Plain(_) => {
                let reached = tenths(sent, total);
                if reached > transfer.tenths && sent < total {
                    transfer.tenths = reached;
                    let progress = transfer.describe(now);
                    let line = format!(
                        "[{}/{}] {} · {progress}",
                        state.done, inner.total, state.label
                    );
                    inner.line(&mut state, &line);
                }
            }
            Output::View(_) => {
                let Some(view) = state.current() else {
                    return;
                };
                let shown = view.sent.map(|shown| percent(shown, total));
                let size_changed = view.size != Some(total);
                view.sent = Some(sent);
                view.size = Some(total);
                if size_changed || shown != Some(percent(sent, total)) {
                    inner.show(&state);
                }
            }
        }
    }

    fn end(&self, summary: &str) {
        let mut state = self.inner.state.lock();
        let elapsed = state
            .step_started
            .map(|at| self.inner.since(at))
            .unwrap_or_default();
        let line = format!(
            "{} [{}/{}] {summary} in {}",
            self.inner.mark("✓", "32"),
            state.done,
            self.inner.total,
            duration(elapsed)
        );
        if let Some(view) = state.current() {
            view.state = StepState::Done;
            view.summary = summary.to_owned();
            view.millis = Some(millis(elapsed));
            view.detail.clear();
            view.check = None;
        }
        self.inner.close(&mut state, &line);
    }

    fn fail(&self) {
        let mut state = self.inner.state.lock();
        let elapsed = state
            .step_started
            .map(|at| self.inner.since(at))
            .unwrap_or_default();
        let waiting = match (&state.check, state.detail.is_empty()) {
            (Some(url), _) => format!(" while waiting for the Tailscale SSH check at {url}"),
            (None, false) => format!(" while {}", state.detail),
            (None, true) => String::new(),
        };
        let line = format!(
            "{} [{}/{}] {}{waiting} failed after {}; {} in total",
            self.inner.mark("✗", "31"),
            state.done,
            self.inner.total,
            state.label,
            duration(elapsed),
            duration(self.inner.since(self.inner.started))
        );
        // A window shows the error itself beside the step.
        let summary = format!("{} failed", state.label);
        if let Some(view) = state.current() {
            view.state = StepState::Failed;
            view.summary = summary;
            view.millis = Some(millis(elapsed));
        }
        self.inner.close(&mut state, &line);
    }

    /// Prints `what` with the command's total time.
    pub fn finish(&self, what: &str) {
        let mut state = self.inner.state.lock();
        let line = format!(
            "{what} in {}",
            duration(self.inner.since(self.inner.started))
        );
        self.inner.line(&mut state, &line);
    }

    /// A callback for uploads and downloads to `host`.
    pub fn transfer_reporter<'a>(&'a self, host: &'a str) -> impl Fn(Progress) + Send + Sync + 'a {
        move |progress| match progress {
            Progress::Uploading { sent, total } => self.transfer(sent, total),
            Progress::Disconnected(why) => {
                self.note(&format!("interrupted: {why}; resuming from what arrived"));
            }
            Progress::Message(line) => self.ssh_line(host, &line, false),
        }
    }

    /// A callback for a step on `host` that shows the last line ssh or the
    /// host wrote as what the step is waiting on.
    pub fn host_reporter<'a>(&'a self, host: &'a str) -> impl Fn(&str) + Send + Sync + 'a {
        move |line| self.ssh_line(host, line, true)
    }

    /// Shows a line ssh wrote to stderr. A Tailscale SSH check's URL opens
    /// in the browser and stays on screen, and the step waits on it until
    /// it ends; any other line becomes the step's detail when `show` is set.
    fn ssh_line(&self, host: &str, line: &str, show: bool) {
        let Some(url) = crate::ssh::tailscale_check_url(line) else {
            if show && !line.is_empty() && self.inner.state.lock().check.is_none() {
                self.detail(&format!("{host}: {line}"));
            }
            return;
        };
        let opened = {
            let mut state = self.inner.state.lock();
            if state.check.as_deref() == Some(url) {
                return;
            }
            state.check = Some(url.to_owned());
            if let Some(view) = state.current() {
                view.check = Some(url.to_owned());
            }
            if state.opened.iter().any(|seen| seen == url) {
                None
            } else {
                state.opened.push(url.to_owned());
                Some(self.inner.open(url))
            }
        };
        match opened {
            Some(Ok(true)) => {
                self.note(&format!(
                    "{host} asks for a Tailscale SSH check; opened {url} in your browser"
                ));
                self.detail("waiting for Tailscale SSH check (approve in your browser)");
            }
            Some(Err(error)) => {
                self.note(&format!(
                    "{host} asks for a Tailscale SSH check; open {url} in a browser (opening it failed: {error:#})"
                ));
                self.detail("waiting for Tailscale SSH check (open the URL above)");
            }
            Some(Ok(false)) | None => {
                self.note(&format!(
                    "{host} asks for a Tailscale SSH check; open {url} in a browser"
                ));
                self.detail("waiting for Tailscale SSH check (open the URL above)");
            }
        }
    }
}

impl Drop for Steps {
    fn drop(&mut self) {
        if let Some(bar) = self.inner.state.lock().bar.take() {
            bar.finish_and_clear();
        }
    }
}

impl Inner {
    /// The time now, on the test's clock when there is one.
    fn now(&self) -> Instant {
        self.clock
            .as_ref()
            .map_or_else(Instant::now, TestClock::now)
    }

    /// The time since `at`.
    fn since(&self, at: Instant) -> Duration {
        self.now().saturating_duration_since(at)
    }

    /// Writes a line that stays, above the current step's bar.
    fn line(&self, state: &mut State, line: &str) {
        state.last_line = Some(self.now());
        match &self.output {
            Output::Terminal => match &state.bar {
                Some(bar) => bar.suspend(|| eprintln!("{line}")),
                None => eprintln!("{line}"),
            },
            Output::Plain(out) => {
                let mut out = out.lock();
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
            // A window is shown each step, never lines.
            Output::View(_) => {}
        }
    }

    fn close(&self, state: &mut State, line: &str) {
        if let Some(bar) = state.bar.take() {
            bar.finish_and_clear();
        }
        state.step_started = None;
        self.line(state, line);
        self.show(state);
    }

    /// Hands a window every step as it stands; nothing elsewhere.
    fn show(&self, state: &State) {
        if let Output::View(show) = &self.output {
            show(&state.views);
        }
    }

    fn mark(&self, mark: &str, color: &str) -> String {
        match self.output {
            Output::Terminal => format!("\x1b[{color}m{mark}\x1b[0m"),
            Output::Plain(_) | Output::View(_) => mark.to_owned(),
        }
    }

    /// Opens `url` with the opener; false when there is none.
    fn open(&self, url: &str) -> Result<bool> {
        let Some(opener) = &self.opener else {
            return Ok(false);
        };
        #[expect(
            clippy::disallowed_methods,
            reason = "detached: open or xdg-open shows a sign-in page in the browser, which outlives it"
        )]
        let mut child = Command::new(opener)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| anyhow::anyhow!("starting {}: {error}", opener.display()))?;
        std::thread::Builder::new()
            .name("river-pilot-open-browser".to_owned())
            .spawn(move || {
                let _ = child.wait();
            })?;
        Ok(true)
    }

    /// Without a terminal, says every 10 s what a step still waits on.
    fn heartbeat(&self) {
        let mut state = self.state.lock();
        let Some(started) = state.step_started else {
            return;
        };
        if state.last_line.is_some_and(|at| self.since(at) < HEARTBEAT) {
            return;
        }
        let now = self.now();
        let doing = match (&state.transfer, state.detail.is_empty()) {
            (Some(transfer), _) => transfer.describe(now),
            (None, false) => state.detail.clone(),
            (None, true) => "working".to_owned(),
        };
        let line = format!(
            "[{}/{}] {} · {doing} · {}",
            state.done,
            self.total,
            state.label,
            duration(self.since(started))
        );
        self.line(&mut state, &line);
    }
}

fn heartbeat(inner: &Weak<Inner>) {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let Some(inner) = inner.upgrade() else {
            return;
        };
        inner.heartbeat();
    }
}

impl Transfer {
    fn describe(&self, now: Instant) -> String {
        let secs = now.duration_since(self.started).as_secs_f64();
        let moved = self.sent.saturating_sub(self.first);
        let mut text = format!("{} / {}", human_bytes(self.sent), human_bytes(self.total));
        if secs >= 0.5 && moved > 0 {
            let per_sec = moved as f64 / secs;
            let left = self.total.saturating_sub(self.sent) as f64 / per_sec;
            text.push_str(&format!(
                " · {}/s · ETA {}",
                human_bytes(per_sec as u64),
                eta(Duration::from_secs_f64(left))
            ));
        }
        text
    }
}

impl State {
    /// The view of the step under way, in a window's steps.
    fn current(&mut self) -> Option<&mut StepView> {
        self.step_started?;
        let at = self.done.checked_sub(1)?;
        self.views.get_mut(at)
    }
}

fn percent(sent: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    (u128::from(sent) * 100 / u128::from(total)) as u64
}

fn millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

fn tenths(sent: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    (u128::from(sent) * 10 / u128::from(total)) as u64
}

fn spinner_style() -> ProgressStyle {
    ProgressStyle::with_template("{prefix:.bold.dim} {spinner:.cyan} {wide_msg} {secs:.dim}")
        .expect("static template")
        .with_key(
            "secs",
            |state: &ProgressState, out: &mut dyn std::fmt::Write| {
                let _ = write!(out, "{}", duration(state.elapsed()));
            },
        )
}

fn bar_style() -> ProgressStyle {
    ProgressStyle::with_template(
        "{prefix:.bold.dim} {msg} {bar:30.cyan/dim} {sizes} · {rate} · ETA {left} {secs:.dim}",
    )
    .expect("static template")
    .progress_chars("━╸─")
    .with_key(
        "secs",
        |state: &ProgressState, out: &mut dyn std::fmt::Write| {
            let _ = write!(out, "{}", duration(state.elapsed()));
        },
    )
    .with_key(
        "sizes",
        |state: &ProgressState, out: &mut dyn std::fmt::Write| {
            let _ = write!(
                out,
                "{} / {}",
                human_bytes(state.pos()),
                human_bytes(state.len().unwrap_or_default())
            );
        },
    )
    .with_key(
        "rate",
        |state: &ProgressState, out: &mut dyn std::fmt::Write| {
            let _ = write!(out, "{}/s", human_bytes(state.per_sec() as u64));
        },
    )
    .with_key(
        "left",
        |state: &ProgressState, out: &mut dyn std::fmt::Write| {
            let _ = write!(out, "{}", eta(state.eta()));
        },
    )
}

/// The program that opens a URL in the default browser: `open` on macOS,
/// `xdg-open` on Linux with a display, none when `RIVER_PILOT_NO_BROWSER` is set
/// to anything but `0`.
fn default_opener() -> Option<PathBuf> {
    if std::env::var_os("RIVER_PILOT_NO_BROWSER")
        .is_some_and(|value| value != "0" && !value.is_empty())
    {
        return None;
    }
    if cfg!(target_os = "macos") {
        return Some("open".into());
    }
    let display = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    display.then(|| "xdg-open".into())
}

/// `bytes` in binary units with one decimal: `25.0 MiB`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// An elapsed time: `6.1s`, `2m 05s`, `1h 03m`.
pub fn duration(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => format!("{:.1}s", elapsed.as_secs_f64()),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// A time left, to the second: `3s`, `2m 05s`.
fn eta(left: Duration) -> String {
    match left.as_secs() {
        secs @ 0..60 => format!("{secs}s"),
        _ => duration(left),
    }
}

/// The rate `bytes` moved at since `since`: `4.1 MiB/s`.
pub fn rate(bytes: u64, since: Instant) -> String {
    let secs = since.elapsed().as_secs_f64().max(0.001);
    format!("{}/s", human_bytes((bytes as f64 / secs) as u64))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock()).into_owned()
        }
    }

    #[tokio::test]
    async fn a_large_upload_without_a_terminal_prints_a_line_per_tenth_at_most() -> Result<()> {
        let capture = Capture::default();
        // On a clock that stands still, so no heartbeat adds a line however
        // long the loop takes here.
        let steps = Steps::plain_on(2, Box::new(capture.clone()), None, TestClock::default());
        let total = 25 * 1024 * 1024 + 123;
        steps
            .step(
                "Uploading river-pilot-daemon to box",
                async {
                    let report = steps.transfer_reporter("box");
                    let mut sent = 0;
                    while sent < total {
                        sent = (sent + 256 * 1024).min(total);
                        report(Progress::Uploading { sent, total });
                    }
                    Ok(sent)
                },
                |sent| format!("Uploaded river-pilot-daemon ({})", human_bytes(*sent)),
            )
            .await?;
        steps.finish("Installed");
        let output = capture.text();
        let lines: Vec<_> = output.lines().collect();
        assert_eq!(
            lines[0], "[1/2] Uploading river-pilot-daemon to box",
            "{output}"
        );
        assert!(
            lines.len() <= 12,
            "one start, at most nine tenths, one end, one total:\n{output}"
        );
        assert!(
            lines[1].starts_with("[1/2] Uploading river-pilot-daemon to box · 2.8 MiB / 25.0 MiB"),
            "{output}"
        );
        assert!(
            lines[lines.len() - 2]
                .starts_with("✓ [1/2] Uploaded river-pilot-daemon (25.0 MiB) in "),
            "{output}"
        );
        assert!(
            lines[lines.len() - 1].starts_with("Installed in "),
            "{output}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_step_says_what_it_was_waiting_on() {
        let capture = Capture::default();
        let steps = Steps::plain(3, Box::new(capture.clone()), None);
        let failed = steps
            .step(
                "Connecting to box",
                async {
                    steps.host_reporter("box")("#     https://login.tailscale.com/a/xyz");
                    steps.host_reporter("box")("Connection to 100.64.0.1 port 22 timed out");
                    Err::<(), _>(anyhow::anyhow!("gave up"))
                },
                |()| String::new(),
            )
            .await;
        assert!(failed.is_err());
        let output = capture.text();
        assert!(
            output.contains("box asks for a Tailscale SSH check; open https://login.tailscale.com/a/xyz in a browser"),
            "{output}"
        );
        assert!(
            output.contains(
                "✗ [1/3] Connecting to box while waiting for the Tailscale SSH check at https://login.tailscale.com/a/xyz failed after "
            ),
            "{output}"
        );
    }

    /// Without a terminal, a step that goes `HEARTBEAT` without a line says
    /// what it still waits on, once per `HEARTBEAT`.
    #[test]
    fn a_waiting_step_says_so_once_per_heartbeat() {
        let capture = Capture::default();
        let clock = TestClock::default();
        let steps = Steps::plain_on(3, Box::new(capture.clone()), None, clock.clone());
        steps.begin("Starting river-pilot-daemon on box");
        steps.detail("box: started river-pilot-daemon");
        clock.advance(HEARTBEAT - Duration::from_millis(100));
        steps.inner.heartbeat();
        clock.advance(Duration::from_millis(100));
        steps.inner.heartbeat();
        steps.inner.heartbeat();
        clock.advance(HEARTBEAT);
        steps.inner.heartbeat();
        assert_eq!(
            capture.text(),
            "[1/3] Starting river-pilot-daemon on box
[1/3] Starting river-pilot-daemon on box · box: started river-pilot-daemon · 10.0s
[1/3] Starting river-pilot-daemon on box · box: started river-pilot-daemon · 20.0s
"
        );
    }

    /// A window's steps: every planned step from the start, a running
    /// step's detail, check and bytes, at most one change per percent of a
    /// transfer, and how each ended.
    #[tokio::test]
    async fn a_window_is_shown_every_step_as_it_changes() -> Result<()> {
        let shown = Arc::new(Mutex::new(Vec::<Vec<StepView>>::new()));
        let steps = {
            let shown = shown.clone();
            Steps::view(
                2,
                &[
                    "Connecting to box".to_owned(),
                    "Uploading to box".to_owned(),
                ],
                Box::new(move |steps| shown.lock().push(steps.to_vec())),
            )
        };
        let last = || shown.lock().last().cloned().unwrap_or_default();
        assert!(
            shown.lock().is_empty(),
            "nothing is shown before a step begins"
        );
        steps
            .step(
                "Connecting to box",
                async {
                    let first = last();
                    assert_eq!(first[0].state, StepState::Running);
                    assert_eq!(
                        (first[1].label.as_str(), first[1].state),
                        ("Uploading to box", StepState::Pending)
                    );
                    steps.host_reporter("box")("#     https://login.tailscale.com/a/xyz");
                    assert_eq!(
                        last()[0].check.as_deref(),
                        Some("https://login.tailscale.com/a/xyz")
                    );
                    Ok(())
                },
                |()| "box runs linux".to_owned(),
            )
            .await?;
        let connected = last();
        assert_eq!(connected[0].state, StepState::Done);
        assert_eq!(connected[0].summary, "box runs linux");
        assert_eq!(connected[0].check, None, "a check ends with its step");
        let before = shown.lock().len();
        let failed = steps
            .step(
                "Uploading to box",
                async {
                    let report = steps.transfer_reporter("box");
                    for sent in (0..=10_000u64).step_by(10) {
                        report(Progress::Uploading {
                            sent,
                            total: 10_000,
                        });
                    }
                    Err::<(), _>(anyhow::anyhow!("upload truncated"))
                },
                |()| String::new(),
            )
            .await;
        assert!(failed.is_err());
        let uploads = shown.lock().len() - before;
        assert!(
            uploads <= 1 + 101 + 1,
            "the start, a change per percent, the end: {uploads}"
        );
        let ended = last();
        assert_eq!(ended[1].state, StepState::Failed);
        assert_eq!(ended[1].summary, "Uploading to box failed");
        assert_eq!((ended[1].sent, ended[1].size), (Some(10_000), Some(10_000)));
        Ok(())
    }

    #[test]
    fn sizes_and_times_read_like_uv() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(12_897_485), "12.3 MiB");
        assert_eq!(human_bytes(25 * 1024 * 1024), "25.0 MiB");
        assert_eq!(duration(Duration::from_millis(6_140)), "6.1s");
        assert_eq!(duration(Duration::from_secs(125)), "2m 05s");
        assert_eq!(duration(Duration::from_secs(3_780)), "1h 03m");
        assert_eq!(eta(Duration::from_millis(3_900)), "3s");
    }
}
