# River Pilot

## Responsiveness

Visible lag is a bug. Input, Send, thread selection, tab selection, and pane resizing must give feedback on the next frame. Target 16 ms for local interaction work, including long transcripts and concurrent agent activity.

- Never wait for IPC, disk, Git, model startup, or a network request before acknowledging an interaction. Show pending work immediately; do not imply it succeeded. Reconcile by request ID, not prompt text. Preserve failed submissions and newer drafts.
- Keep open documents and the last known thread details cached across thread switches. Refresh in the background. An already-loaded active tab must not return to a loading screen. Cold, uncached documents may show loading feedback.
- Keep render work local to the visible surface. Background threads, collapsed traces, and offscreen history must not force expensive visible rerenders. Use stable props, selective subscriptions, and bounded rendering where measurements call for them.
- Do not scan event history or perform filesystem work under a shared lock on an interaction path. Index queries by their actual filters. Do not make unrelated threads wait for one thread's metadata refresh.
- Measure before changing performance-sensitive code. Separate input-to-feedback time, React render/commit time, layout/paint time, IPC time, and backend work. React Profiler diagnoses renders; WebKit's timeline diagnoses main-thread stalls and layout. Neither replaces an interaction regression test.
- Test slow and failed backends deliberately. Local feedback must not depend on a fast development database or provider. Check repeated latency samples, not one favorable run.

## Errors

The agent sees errors, not the user. A user who sees an error only pastes it into the agent, so send it there.

- Report every window error through `report()` in `src/report.ts`; never add an error banner, status-bar error line, or toast. On the host, use `errors::report` instead of emitting `river-pilot-error`.
- An error caused by an agent or a thread's own work goes to that thread's agent: a tool error when the agent called something, otherwise `report(error, threadId)`.
- Any error with no thread behind it, or one whose thread cannot take it, goes to the debug log (`console.debug` in the window, daemon log on the host), never the status bar.
- Only an error that needs the user's own hands, such as signing in or a permission only the user can give, may reach the user, as a Needs-you card that spells out the fix. Never show raw error text there.
- Inline errors stay in the form or dialog the user is filling in.

## Third-party services

River Pilot must stay self-sustainable. Do not add a dependency (a crate, package, SDK, or feature) that requires a third-party service to work. A model provider the user configures with their own URL and key is the user's choice, not such a dependency. These are already allowed:

- The OAuth sign-ins River Pilot already implements: the hosted sign-in preset, OpenAI, Anthropic, and the others already in place. A new OAuth provider is not among them.
- Iroh, which is community-driven.

Anything else that needs a third-party service needs the maintainer's approval first.

## Telemetry

River Pilot sends no telemetry or usage analytics. Do not add analytics, OTLP export, crash reporting, or identifier-carrying pings.

Run `pnpm run check`, relevant `pnpm test` cases, and focused native regressions with `pnpm run test:desktop -- --spec tests/<file>.e2e.mjs` from `apps/desktop`. The desktop runner creates a fresh app, database, home, Git configuration, workspace, and provider for each spec. Use fixture gates for pending operations and completion barriers for streamed results; fixed sleeps are not synchronization. Native tests run without retries, not during publication. Never point a test at the user's database or run the app's live agents as a test fixture.

For Rust changes, run Cargo check, strict all-feature/all-target Clippy (`cargo clippy --workspace --all-targets --all-features -- -D warnings`), `cargo fmt --check`, `cargo sort --workspace --check`, and the relevant tests. Keep test builds isolated from concurrent agents' builds. Do not install over, kill, or restart the running River Pilot app while it hosts this thread.

## Repository

- `crates/`: the Rust workspace (core, harness, daemon, installer, sync, and the phone wire protocol in `relay-protocol`).
- `apps/desktop`: the Tauri desktop app (`src/` React, `src-tauri/` Rust) and its tests and scripts.
- `apps/ios`, `apps/android`: the phone apps.
- `skills/`: the agent skills compiled into River Pilot.
- Before every commit, run `scripts/pre-commit` when present at the repository root; in a standalone checkout, run `scripts/scan-secrets.sh <base> HEAD` before pushing (and keep secrets and private identifiers out of commits, code, and assets).
- Images under `docs/` or `apps/*/docs/` are generated from synthetic fixtures, free of stray paths or legacy names, and referenced from a tracked Markdown file.
