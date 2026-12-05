# UI lab

From `apps/desktop`, `pnpm run web`, then open `http://127.0.0.1:1420/lab.html` in a browser. The
lab is the real window on a fake host (`apps/desktop/src/lab/host.ts`): no daemon, no model,
no thread of yours. It lists scenes;
`lab.html?scene=threads&theme=light&palette=mac` opens one in a mode and a
theme. Use it to see a state without producing it, at any window width.

A scene (`apps/desktop/src/lab/scenes.ts`) is the answers a host gives the window: `rows`
and `snapshot` at startup, each thread's transcript, details, workspace and
context. `apps/desktop/src/lab/fixtures/tidewatch.json` was recorded from a development
build working in a sample project, then stripped of paths, logins and host
names; `apps/desktop/tests/lab-host.test.ts` fails if any come back. A call no scene answers
is logged as `lab: no answer for <command>` and listed in
`window.__riverPilotLab.unanswered`, so a new startup call shows up as a gap, not as
a blank window. Writes are accepted and dropped. `window.__riverPilotLab.emit` sends
the window an event a host or the menu bar would, such as
`emit('river-pilot-open-settings')`.

The `chief-decisions` scene is a Chief of Staff's conversation across four
warps, with open decisions in its dock.

The `setup-warp`, `setup-history`, `setup-inbox` and `setup-prs` scenes are a
team pretraining a code model: its warp, its week in History, its Inbox and
its pull requests. The setup wizard's pictures (`apps/desktop/src/setup/`) are
crops of them, 520 by 340 points at twice that in pixels, taken in every
built-in theme in dark and in light. Each theme and mode has one sheet, the
four pictures one under another (warp, History, Inbox, pull request), and the
wizard shows the worn theme's (`apps/desktop/src/firstrun.css`); a new built-in
theme needs its two sheets and its two rules there.

The `flight` scene is a large fleet that keeps moving: thirteen warps and some
130 threads, a Chief of Staff in its Staff warp, and a fake host
(`apps/desktop/src/lab/flightSim.ts`) that goes on sending what a daemon
would, so agents launch, report, wait on the user, fail and finish by
themselves. `window.__riverPilotLab.flight` has `stop()`, `start()` and `burst()`,
which makes several things happen at once. Its host lists eight providers'
models, more than the Genesis theme's model picker shows side by side; the
thread the scene opens on is in the middle of a turn, so the picker opens from
a thread that is not. It is the scene to watch the Genesis theme in:
`lab.html?scene=flight&theme=dark&palette=sortie`.

The Genesis theme has versions, chosen from a strip of tabs in the title bar
(`apps/desktop/src/sortie/version.ts`): Full and Calm.
`&version=calm` opens a scene in one, and the address follows the tab chosen,
so a reload keeps it. Full draws the open thread's turn behind the chat; the
thread the `flight` scene opens on works for a few steps, rests for a few
seconds, and works again.

`lab.html?sounds=1` is not a scene but a board
(`apps/desktop/src/lab/soundBoard.ts`): one button for each of Genesis's
sounds, a slider for its chatter, and a button that plays a busy ten seconds.

`apps/desktop/lab.html` is not a build input, so the lab never ships.
