# Architecture

Three Rust crates. `harness` runs one agent session against a model API and
knows nothing about threads. `core` (`river-pilot-core`) is the durable runtime:
threads, the SQLite store, queues, delegation, warps, sleep and persist,
records, plans, PRs, git, workflows, agent sessions, providers, config, and
the team outbox. It has no Tauri dependency; `cargo test -p river-pilot-core`
drives a thread headlessly against a fake provider. `core::session` names
every request a client makes of the core as one `Request` enum with one
handler. `src-tauri` is the desktop adapter: it implements core's `Events`
(Tauri emit) and `Platform` (notifications, badge, keep-awake, opening files
and URLs, window focus) traits and owns the window, menu, Tauri commands, and
updates. Its commands go through one `link::Client` session with the
`river-pilot-daemon` on the same machine. `daemon` (`river-pilot-daemon`) is the core
with no window, serving sessions on its control socket and linking to its
peers (`core::peers`, `core::replica`) over the same session protocol.

A user-side transcript item carries a `message`, one tagged
`core::message::Message`: `text` (what the user typed), `request` (another
thread's work request), `answer` (each answered question with its prompt,
options and answer), or `notice` (a tick, reminder, resume, or restart notice
River Pilot wrote). Clients render the message from its fields. `message::prompt`
builds the text the model reads at the model call. That text is not stored
for display. When a message is delivered is not part of the message.

## Transcript memory

Rust stores full history and serves message pages from SQLite. The UI releases a
thread's loaded pages when its last viewer closes. Returning to a thread reloads
its recent page and any pages needed to restore the saved reading position.
Startup requests the selected thread's page before metadata. Background histories
stay unloaded. Scrolling toward the top loads earlier messages automatically,
one page at a time, without moving the visible messages.
Collapsed work blocks unmount their contents; reopening rebuilds them from the
loaded page. Typing does not regroup or render the unchanged transcript.
