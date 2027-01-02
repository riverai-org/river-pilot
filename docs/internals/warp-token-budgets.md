# Per-Warp Token Budgets

Design for an optional, user-controlled token budget on any warp in River Pilot. Budgets are unset and disabled by default: warps without a budget keep identical runtime, storage, sync, and UI behaviour.

---

## 1. Goals and Non-Goals

### Goals

- **Optional guardrail, zero default overhead.** A warp has no token budget unless the user sets one. Unbudgeted warps take an O(1) atomic fast path, run no extra SQL writes on model calls, show no header meter, and trigger no notices.
- **Hard runtime enforcement before every model call.** Enforcement lives in `river-pilot-core`, never in prompts or instructions. Every model call made for a thread in a budgeted warp is gated and counted, including regular turns, proactive and manual compaction, context-limit retry compaction, and background thread-scoped calls (`title.rs`, `memory_dream.rs`), while uncounted speculative suggestion calls (`next_message`) are disabled on budgeted warps.
- **User-only control.** Only the human user (via desktop/CLI) can set, raise, reset, or clear a warp budget. Agents cannot modify a budget, dissolve a budgeted warp, move threads out of a budgeted warp, or spawn onto another computer or into another warp to escape a budget.
- **Clean park and instant release.** Reaching the budget parks foreground model calls on a per-warp wait gate (stored status stays `Status::Running`, desktop UI derives `"Waiting for token budget"` from `thread.status === "running"` + spent `warpBudgets`, and `keep_awake` best-effort excludes parked threads without active local tools) and raises one Needs-you card. Local tools already running or already emitted finish before the thread parks (spending zero extra tokens); **Stop** always cancels immediately. Raising, resetting, or clearing the budget, dissolving the warp, or moving a thread out releases parked threads immediately with full delegation, queue, and lifecycle fidelity.
- **Rolling-upgrade and rollback safety.** Storage and wire additions are strictly additive (`log::LOCAL`, no `PRAGMA user_version` bump or new feature fence), never break older linked hosts or older desktop windows, and leave the iPhone and Android apps untouched.

### Non-Goals

- Cancelling already-running or already-emitted local tool calls when a token budget trips (a token budget limits model calls, local tools spend no tokens, and **Stop** always cancels immediately).
- Distributed cross-host token leasing across threads running concurrently on two or more computers in the same warp.
- Dollar-cost estimation, provider billing reconciliation, or free-tier quota replacement.
- Phone UI changes (desktop only).

---

## 2. Design Decisions (Accepted)

### 2.1 Enforcement Mechanism: Pre-Call Wait Gate

When a foreground thread enters `RoutedClient::stream` (`crates/core/src/providers.rs`) and its warp's token budget is spent, the call parks on an in-memory per-warp `tokio::sync::watch` gate instead of terminating and later reconstructing the turn:

- **Stored status stays `Status::Running`; UI state is derived:** Parking does **not** mutate `thread.status` (eliminating every `Running ↔ Waiting` clamp, restore, approval, sleep, and steer-abort race by construction). Desktop UI (PR 2) derives `"Waiting for token budget"` from `thread.status === "running"` plus the warp's spent entry in `warpBudgets` (`usedTokens >= limitTokens`). A best-effort refcounted `Agent::budget_parked` set excludes parked threads (without running local tools) from `keep_awake::refresh` (`crates/core/src/keep_awake.rs`).
- Raising, resetting, or clearing the budget, dissolving the warp locally, or moving a thread out (including `CreateWarp`) calls `wake(&warp_id, ...)`, releasing every parked future immediately to re-check SQLite and proceed in place. Locally budgeted warps ignore peer-originated `DISSOLVED_WARPS` tombstones (`warps.rs`, matching `shared_warp_ids`) so a linked peer agent cannot dissolve a budgeted warp.
- Neither `Phase::Sampling` nor `Phase::Compacting` in `crates/harness/src/coordinator.rs` has a total deadline, and `Coordinator::stop()` (`abort_model()`) drops the parked future immediately on **Stop** or **Kill**. **Zero changes to `crates/harness`.**
- Auxiliary detached calls (`title.rs`, `memory_dream.rs`) pass `.background()` and fail fast without parking; `next_message` skips budgeted warps so no uncounted speculative calls run.
- Persistent ticks (`crates/core/src/sleep.rs`, `wake_requests_due`) skip threads in a spent warp so a tick never steers, aborts, or re-parks a waiting thread.

**Considered and rejected: Stop-All-style stop and resume.** An earlier implementation stopped every working thread in the warp on exhaustion (`Coordinator::stop_for_budget`, paired `FunctionCallOutput` rewriting, a `warp_budget_stopped` table, custom `Store::write_event` request-holding, `mark_interrupted_for_recovery_preserving`, `resume_stopped_with`, and `sleep.rs` exclusions). It worked, but required ~1,534 net production lines (~2× target) and introduced a large stop-versus-resume concurrency surface. Switching to the pre-call wait gate removes the entire stop/resume state machine by construction, requires zero harness edits and only one SQLite table, and cuts PR 1a by ~60% (~600–650 net production lines). The one accepted trade-off is that local tool calls already running or already emitted finish before the thread parks; **Stop** cancels them immediately.

### 2.2 Token Metric: Raw Total Tokens

Count raw total tokens: `usage.input_tokens.saturating_add(usage.output_tokens)` (falling back to `usage.total_tokens` when both are zero), isolated in a single pure helper `counted_tokens(usage)` in `crates/core/src/warp_budgets.rs`. This matches **Analytics → Tokens → By warp** (`crates/core/src/analytics.rs`) 1:1 across all providers, bounds high-context cached-read loops, and stays a one-function change if uncached input + output is ever preferred. Dialog helper copy states plainly that cached prompt reads count.

### 2.3 Multi-Host Warps: Local-Only in PR 1a, Owner Forwarding in PR 1b

- **PR 1a (local enforcement, no forwarding):** Registers the `warp_token_budgets` capability (refusing budget mutations sent to older daemons with `"Update River Pilot on {computer} to use token budgets."`), refuses setting or raising a token budget while this host has any linked peer (`"Token budgets aren't available yet on computers linked to other computers."`; clearing or reducing an existing budget is always allowed), and refuses linking another computer in either direction while local budgets exist (`"Remove warp token budgets on this computer before linking another computer. Budgets across linked computers are coming soon."`). Also refuses cross-host additions to any locally budgeted warp (`Action::AssignWarp`, `Action::MoveThread`, remote `workflow::create` / `import`, `handoff::fork_to_host`, `WarpOp::Spawn` with `host`, and peer-forwarded `WarpOp::Spawn`) and reconciles orphaned budgets whenever moving or purging the last member implicitly deletes an empty warp. `river-pilot-warp-budgets` is marked `host_only` in `crates/core/src/link/serve.rs`, and `warp_budgets` lives in `log::LOCAL`. **What an older linked peer sees in PR 1a:** nothing — `warps.body`, `threads.body`, `PRAGMA user_version`, and all replicated tables are byte-for-byte unchanged, and peers never receive `river-pilot-warp-budgets`.
- **PR 1b (follow-on multi-host forwarding):** Adds the `warp_token_budgets` peer capability, owner forwarding to an all-on-one-peer warp, hub-synthesized Needs-you cards from cached peer `WarpBudget` snapshots, and the `<Host> only` fallback header badge.

### 2.4 UX Decisions

- Include the optional blank **Token budget (optional)** field on both **Create warp** and **Edit warp**.
- Include inline **Reset used** and **Remove budget** buttons in **Edit warp**, applied on Save so Cancel stays non-destructive.

---

## 3. Storage and Wire Shape

### 3.1 SQLite Schema (`log::LOCAL`, No `PRAGMA user_version` Bump)

One new table in `Store::open` (`crates/core/src/store.rs`), registered in `log::LOCAL` (`crates/core/src/log.rs`):

```sql
CREATE TABLE IF NOT EXISTS warp_budgets(
    warp_id TEXT PRIMARY KEY,
    limit_tokens INTEGER NOT NULL CHECK(limit_tokens >= 1 AND limit_tokens <= 1000000000000),
    used_tokens INTEGER NOT NULL DEFAULT 0 CHECK(used_tokens >= 0 AND used_tokens <= 1000000000000),
    spent_at TEXT,
    created_at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT(strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
```

- Separate from `warps.body` and `threads.body`: zero impact on replicated warps, phones, or `PRAGMA user_version` (`2` on a fresh store). Rollback to an older daemon opens the database cleanly with no errors.
- Shared bounds constant across UI, Rust validation, SQLite `CHECK`, and SQL accumulation clamp: `MIN_WARP_BUDGET_TOKENS = 1`, `MAX_WARP_BUDGET_TOKENS = 1_000_000_000_000` (fits inside JavaScript `Number.MAX_SAFE_INTEGER` and far below `i64::MAX`).

### 3.2 Wire Types and Events

- `WarpBudget { warpId, host, limitTokens, usedTokens, spentAt?, updatedAt }`
- `WarpBudgetPatch`: tagged enum `{ op: "set", limitTokens, resetUsed? } | { op: "clear" }` on `Action::UpdateWarp { budget?: WarpBudgetPatch }` (`None` = unchanged, preserving phone rename/recolor sheets and inline renames); `Action::CreateWarp { budgetLimit?: number }`.
- `Notice.edit_warp: Option<String>` (`editWarp`) deduplicated by warp ID in `errors::insert_notice_locked`, withdrawn via `errors::withdraw_warp_budget`.
- Whole-state event `river-pilot-warp-budgets` (`Vec<WarpBudget>`) registered in `session::EVENTS`, `link/tail.rs::PASSED`, `link/tail.rs::LATEST`, `link/serve.rs::WHOLE_STATE_EVENTS`, and `link/serve.rs::wanted` (`host_only` in PR 1a), plus `snapshot["warpBudgets"]` for non-peer callers (omitted for `Actor::Peer` and from `snapshot_since`).
- `crates/relay-protocol` and `crates/core/src/phone_feed.rs`: unchanged (desktop only).

---

## 4. Call Paths and Gate Placement

| Path | Entry point | Behaviour on budgeted / spent warp |
| --- | --- | --- |
| Regular model steps (turns, tools, steers, heartbeats, peer wakes, retries) | `crates/harness/src/coordinator.rs` → `RoutedClient::stream` (`crates/core/src/providers.rs`) | Pre-call `wait_for_budget(..., false)` parks while staying `Status::Running` (excluded from `keep_awake`) until raised/cleared/moved/stopped; post-call `record_model_usage` accumulates tokens atomically and reconciles the Needs-you card on `false → true`. |
| Proactive, manual, and context-limit retry compaction | `crates/harness/src/compaction.rs::summarize_reporting` → `RoutedClient::stream` | Same pre-call park and post-call accounting (`Phase::Compacting` has no total deadline and aborts cleanly on Stop). |
| Thread title generation & memory dream analysis | `crates/core/src/title.rs`, `crates/core/src/memory_dream.rs` → `RoutedClient::background()` | Pre-call fails fast when spent without parking or changing thread status; post-call counts tokens and raises the notice if it trips the limit. |
| Next-message suggestions | `crates/core/src/next_message.rs::suggest_with_trigger` | Returns `None` for threads in a budgeted warp (no uncounted speculative calls). |
| Provider connection probes | `RoutedClient::for_probe()` (`thread_id: None`, `probing: true`) | Not thread-scoped; bypasses gate. |

---

## 5. Behavioural Invariants

1. **Clearing (or raising/resetting/dissolving/moving out) releases parked threads immediately:** `UpdateWarp` (`apply_patch_in` + `finish_patch`), `CreateWarp`, `Action::DeleteWarp`, and `Action::AssignWarp` / `Action::MoveThread` commit the DB update, reconcile the notice via `sync_budget_notice`, emit `river-pilot-warp-budgets` under `warp_budgets_publisher`, and call `warp_budget_waits.wake(&warp_id, ...)`. Parked futures wake, re-check SQLite (matching the exact subscribed warp ID), and send their call.
2. **Delegation, queue, and lifecycle survive by construction:** Turns are never killed or reconstructed, and parked turns stay `Status::Running`. Delegated children keep their parent's active request open; queued user prompts (`Q2..Qn`) stay in strict FIFO order behind the parked turn; `peer_only`, pending `sleep_thread` reminders, external-team auth, non-blocking questions, and `Delegating` stay intact with zero special cases. Persistent ticks (`sleep.rs::wake_requests_due`) skip spent warps so ticks never steer-abort a parked thread. **Stop** drops the parked future via `Coordinator::stop()` / `abort_model()`.
3. **Spent-budget Needs-you card and parked state survive daemon restart:** `warp_budgets::reconcile_startup(core)` runs in `app::start` before `peers::start` and `sleep::start` (and in `sleep::test_restart`) to prune orphaned budgets, sync `active_warp_budgets` / `peers.has_budgets`, backfill `spent_at`, and re-emit Needs-you cards. Because parked turns stay `Status::Running`, `Store::open` treats them as ordinary interrupted running turns (`Disconnected { resuming: true }`) — including with open questions, pending reminders, or a crash right after lifting a budget — and `sleep::resume_interrupted` (including a `peer_only` restart guard) re-enters `RoutedClient::stream` and re-parks cleanly until the budget lifts.
4. **No remote-host spawn or agent escape:** `warp_budgets::check_agent_warp_op` runs in `warps::execute` before `assign_and_raise` and `foreign_target` to block `WarpOp::Spawn { host }`, cross-warp `Spawn`, `from_peer` `Spawn`, `Dissolve`, `Assign`, and `Act { move_thread }` (both leaving and remote joining). `Store::set_thread_warp` enforces non-human leave blocks and cross-host join blocks; `Store::forget_dissolved_warps_with_ids` ignores peer-originated `DISSOLVED_WARPS` for locally budgeted warps; `Actor::RemoteControl` is restricted to `UpdateWarp { budget: None, .. }`; `session::run_in_session`, `Action::MoveThread`, and `handoff::fork_to_host` block cross-host additions; peers never receive `warpBudgets` in `snapshot` or `snapshot_since`.
5. **No stop-versus-refusal races:** Foreground calls park on one gate instead of returning a failing error, so concurrent steps and compactions never race into `Status::Failed`. `add_warp_budget_usage` flips `spent_at` from `NULL` to `Some(now)` atomically once, so late in-flight completions record truthful usage without churning notices. `store.lock()` is always dropped before emitting events, showing notices, or awaiting the `watch` channel.
6. **Consistent numeric bounds and clean desktop state:** `1..=1_000_000_000_000` enforced identically in UI validation, Rust `validate_limit`, SQLite `CHECK`, and the overflow-safe SQL accumulation clamp. Desktop replaces its `warpBudgets` map wholesale from `snapshot.warpBudgets` and `river-pilot-warp-budgets`, so clearing never leaves stale state.

---

## 6. Exact On-Screen Wording

All user-facing copy is plain English, uses the words "token budget" and "warp", contains no planning shorthand, and mentions no dollar amounts.

- **Warp header chip (PR 2):** nothing when unset; `<used> / <limit>` (e.g. `1.20M / 5.00M`, `5.00M / 5.00M`) as a `<button type="button">` with `stopPropagation()`.
- **Thread status while parked (PR 2):** `Waiting for token budget` (non-spinning amber waiting dot).
- **Needs-you card:**
  - Title: `Token budget reached: <Warp name>`
  - Body: `<Warp name> used <used> of its <limit> token budget, so its threads are waiting before their next model call. Raise, reset, or clear the warp's token budget to continue.`
  - Button (PR 2): `Edit warp budget`
- **Create / Edit warp dialog (PR 2):**
  - Label: `Token budget (optional)` · Placeholder: `No limit`
  - Help text: `Counts all input and output tokens across threads in this warp, including cached prompt reads. When the budget is reached, threads finish what they're doing and wait before their next model call. Leave blank for no limit.`
  - Buttons (Edit warp): `Reset used` (applied on Save), `Remove budget`
- **Refusals (PR 1a):** plain English naming "token budget" and "warp" (bounds error, multi-computer warp refusal, cross-host thread refusal, agent escape refusals).

---

## 7. Observability

Low-cardinality local `AtomicU64` diagnostic counters in `crates/core/src/warp_budgets.rs` (`exhaustions`, `calls_refused`, `waiters_entered`, `waiters_released`, `agent_escapes_blocked`) plus structured `tracing` logs. No daemon telemetry, no OTLP export, and no new Grafana panel (per `apps/river-pilot/AGENTS.md`).

---

## 8. PR Split and Test Plan

- **PR 1a (Local Enforcement, `crates/core` only, ~810 code / +893 net prod LOC):** `warp_budgets` table, pre-call wait gate, `.background()` + `next_message` gating, user-only & cross-host refusals, startup reconciliation + restart re-park (`ask_question` + `peer_only` guards), persistent tick skip, local `river-pilot-warp-budgets` event/snapshot, and failing-first tests for all six invariants.
- **PR 1b (Multi-Host Forwarding, follow-on):** `warp_token_budgets` capability, owner forwarding to all-on-one-peer warps, hub-synthesized Needs-you cards, and `<Host> only` fallback badge.
- **PR 2 (Desktop UI):** `WarpHeader` chip, `ThreadIndicator` `"Waiting for token budget"`, `WarpDialog` Create/Edit + Reset/Remove, `NoticeCards` `Edit warp budget`, Vitest + Playwright e2e tests.
