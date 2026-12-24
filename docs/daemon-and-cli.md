# The daemon and the CLI

Every River Pilot machine runs `river-pilot-daemon`, which owns the threads in its store
and keeps their agents working whether or not the app is open. This page
covers installing and running the daemon, the `river-pilot` command line, and
driving River Pilot from scripts and links.

## Daemon

`river-pilot-daemon` is River Pilot without a window: `river-pilot-core` with no desktop, the
host side of [Phones](use-river-pilot-from-your-phone.md), and a Unix control socket. One runs on every
machine, the Mac included; the Mac app is its client, and daemons link to
each other as [Hosts](hosts.md).

```sh
river-pilot daemon install gpu-box   # probe, upload, configure, start
river-pilot daemon status gpu-box
river-pilot daemon stop gpu-box
river-pilot daemon start gpu-box
```

`install` takes any ssh destination; ssh options come from `~/.ssh/config`.
Before it replaces a running daemon, it reads the link level of the app
published on `river-pilot/main` directly over HTTPS (falling back to
`GH_TOKEN`, `GITHUB_TOKEN`, or `gh` only when GitHub won't serve the release
without authentication). A new daemon refuses
clients below its level, so it is installed only once the published app speaks
it. Pass `--force-protocol` when every machine that links to the host already
runs a River Pilot that new. Settings → Hosts installs without contacting
GitHub ([Installing River Pilot from Settings](hosts.md#installing-river-pilot-from-settings)).
It reports three numbered steps, connecting and probing, uploading, and
starting, the same way `river-pilot move` does:

```
✓ [1/3] vm-ada runs linux-aarch64; river-pilot-daemon ccff92f50dd960f9 is new there in 1.4s
✓ [2/3] Uploaded river-pilot-daemon (25.0 MiB) at 9.8 MiB/s, checksum verified in 2.6s
✓ [3/3] river-pilot-daemon ccff92f50dd960f9 running on vm-ada, pid 17123; its config kept in 3.1s
Installed river-pilot-daemon on vm-ada in 7.1s
```

One ssh round trip probes the host: its
platform, whether `~/.local/share/river-pilot/daemon/<sha256[..16]>/river-pilot-daemon`
exists, the hash of the `river-pilot-daemon` that `daemon/current` holds, whether
it has a `config.toml`, and its identity files. Settings → Hosts
runs the same probe before it adds a host, and the same install when asked
([Installing River Pilot from Settings](hosts.md#installing-river-pilot-from-settings)). The binary is
uploaded only when its hash is absent, into `.upload.$$` and renamed into
place after the size and SHA-256 check out, so an interrupted upload leaves
nothing and the next run uploads again. The config is written only when the
host has none, so keys and settings made on the host survive reinstalls and
upgrades; to reseed it, delete `~/.config/river-pilot/config.toml` there and install
again. The seed holds this Mac's model providers and default model and effort. A key stored with `token:` never leaves the Mac: such a provider is
seeded with `env:<ID>_API_KEY` (its id in capitals, `-` as `_`), and you set
that variable on the host. A signed-in account does not travel either: the
host signs in for itself. A second run against the same host transfers
nothing.

The daemon's identity is `remote-control-host-id` in `~/.local/share/river-pilot`
on the host, minted on the first install.

On a host whose `river-pilot-daemon.service` systemd user unit runs this data
directory's `daemon/current/river-pilot-daemon` (see [Daemon as a systemd
service](#daemon-as-a-systemd-service)), `install`, `start`, and `stop` go
through `systemctl --user`: `install` stops the unit, points `current` at
the new build, and starts the unit again, and never starts a second daemon
beside it. Elsewhere (a container or another machine without a systemd user
manager), `start` runs the daemon under an `sh` restart loop: a zero exit
stops it, anything else restarts it with a growing delay. The loop's pid is
`~/.local/state/river-pilot/daemon.pid`, its log `~/.local/state/river-pilot/daemon.log`.
The control socket is `river-pilot-daemon.sock` in `$XDG_RUNTIME_DIR`, else in
`/run/user/<uid>` where systemd puts a user service's runtime directory (an
ssh session often has no `XDG_RUNTIME_DIR`), else
`~/.local/state/river-pilot/daemon.sock`.
`status` reads that socket. On the host itself, `river-pilot-daemon run` runs the
daemon in the foreground, `start` starts the restart loop and `stop` signals
it; neither manages a systemd unit, so stop a daemon its unit runs with
`systemctl --user stop river-pilot-daemon.service`. The daemon keeps its data under
`~/.local/share/river-pilot` like the Mac, reads `~/.config/river-pilot/config.toml` and
reloads it on change. On start the daemon imports every manifest an earlier River Pilot staged in
`~/.local/share/river-pilot/imports/` over ssh, deleting each one it took in, so a
move that build reported still lands. The River Pilot that staged it keeps the
thread read-only as the record of that move; **Recover as a new thread**
there forks a fresh thread from its history if the work should continue
there instead.

On a Mac the app's LaunchAgent, `ai.river.pilot.daemon`, runs the daemon
(`<app>/Contents/MacOS/river-pilot daemon run`), and the window starts nothing
beside it. The window asks for its daemon one request at a time, so the
link's start and another at the same moment never both ask launchd. An agent
launchd loads just now starts the daemon itself (`RunAtLoad`) and is not
kickstarted as well, which would kill that daemon as it starts; one it
already had is kickstarted. A bootstrap that fails because another process
loaded the agent at the same moment counts as loaded, and once launchd has
this app's agent the window never falls back to the restart loop. A daemon
that finds this same build already serving the socket stands down and exits
0, so neither launchd nor the restart loop starts it again against the one
that serves; beside an older build of the same app it still fails, and
launchd retries it until the window or an update replaces that build.

A daemon prints a panic to its stderr, which is its log (the restart loop's
file, the LaunchAgent's, or the systemd unit's journal), as `a thread
panicked at <file>:<line>: <message>`, with the message's URL credentials
taken out as they are from every error it logs. It replaces Rust's own
report of a panic, which prints the message as it is, first thing as the
process starts, before it reads its arguments. `river-pilot-daemon` and the app's
`river-pilot` binary print every panic this way, whatever they run: the window, the
CLI and tool commands' parents included.

### The Mac app's store from before the daemon

Before every machine ran a daemon, the Mac app kept its store in
`~/Library/Application Support/ai.river.pilot`. The first daemon start
copies it into `~/.local/share/river-pilot` and leaves the original in place. The
window still keeps its own files in that folder (`compose`, `webview`,
`webview-id`), so the folder itself is never removed.

The copied store has trees of files (`archive`, `attachments`, `captures`,
`daily`, `exports`). To set aside the ones the daemon's copy holds byte for
byte:

```sh
river-pilot daemon retire-mac-store
```

The running daemon does the work, so it must be running; nothing stops or
restarts. It reads each tree and the daemon's copy of it and compares them
file by file. A tree whose every file has the same bytes in the copy trades
places, in one step, with a link to the copy, and goes to a new folder next
to the old one, so its old paths open the same bytes before and after. It
deletes nothing. A tree is traded once, after a check that nothing in it
changed while it was compared, and a trade is never undone by a later run.
During that check and trade, saving or renaming a document in River Pilot waits
(opening one does not): for one pass over that tree's file names, not for
the comparison. A document already open under an old path keeps watching
the file it opened until it is opened again.

The comparison reads every byte. Whether a file changed while it was being
compared is judged by its size, its times, and whether it is still the same
file; a program that rewrites a file in place, at the same size, within the
file system's clock tick is not seen.

Every other tree stays exactly where it is, with the reason in the answer:
the daemon rewrote, shortened, or removed a file in its copy (it rewrites
an idle thread's archive after the thread changes, at most once every 15
minutes, and a retired or exported thread's at once), a document was saved under an
old path, a file changed during the comparison, the tree has a link in it,
or `archive_directory` has the daemon write thread archives or exported
documents into it. The database, the sign-in and
identity files, and the window's files are never moved.

The answer is JSON:

- `aside`: the new folder.
- `retired`: the trees in it.
- `verified`: the trees in it whose every file the daemon's copy held byte
  for byte when this run compared them; for a tree this run set aside, from
  before the comparison until after the trade. Only these are known to be
  redundant.
- `kept`: the trees left where they were, each with why.
- `unsettled`: trees in the new folder that need a look, each with why.

Once a tree is set aside, what is saved under its old path goes to the
daemon's copy, which then holds something the original does not: that tree
stays in `retired` and leaves `verified`. Run the command again at any time;
it moves nothing that is already aside and compares again. Before removing a
tree from the new folder, run it again and remove only trees in `verified`.

Two cases the command does not settle. If the daemon is killed in the
moment between trading a tree and confirming it, the next run confirms the
tree only if the copy still holds it; if the copy was written in between,
the tree is in `unsettled` until the two are compared by hand. And a program
other than River Pilot that writes under an old path in the moment between a
tree's check and its trade writes to the tree that then moves away from that
path.

No command puts a tree back while the daemon runs: the daemon adds captures
to its copy all day, and a file it wrote the moment before the tree came
back would stop opening under the old path. To put one back, stop the
daemon first. On an installed Mac launchd runs it and starts it again when
it exits, so `river-pilot daemon stop` does not stop it; take its agent out of
launchd, and go on only once `status` says `"running": false`:

```sh
launchctl bootout "gui/$(id -u)/ai.river.pilot.daemon"
river-pilot daemon status
```

Then remove the link at the tree's old path, move the tree there from the
new folder, and start the daemon again:

```sh
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/ai.river.pilot.daemon.plist
```

Stopping the daemon stops every thread on this Mac; they resume when it
starts. What was written to the daemon's copy since stays in the copy. If
you moved the tree to the Trash, put it back from the Trash first.

Once a tree is set aside, do not run a River Pilot from before the daemon on this
Mac. The daemon keeps such a build out only while it runs; started while the
daemon is stopped, that build opens the old database and reaches the daemon's
copy through the links, so what it deletes or rewrites there is deleted or
rewritten in the daemon's store. To go back to such a build, put every tree
back first.

The daemon keeps the old folder locked while it runs, so a River Pilot from before
the daemon cannot open it; that holds when the old database has been removed
from it too.

### Signing in on a host with no window

`river-pilot-daemon sign-in code <account>`, run on the host while its daemon
runs, signs that daemon in to a hosted account: it prints a page to open on any
device, reads the code the page shows, and then asks what the service asks to
share, if anything. New threads stay on the model the host already had, unless
you say to use the account's. `river-pilot-daemon onboard doctor` prints the
command with the account this build has, while nothing is set up. `sign-in
status`, `sign-in sharing`, `sign-in default` and `sign-in sign-out` take the
same account name
([Signing in with a code](providers.md#signing-in-with-a-code)). The command
only calls the running daemon, which finishes the sign-in by itself once it
has the code.

A daemon `install.sh` or `river-pilot daemon install` put there is on no
`PATH`: it is at `~/.local/share/river-pilot/daemon/current/river-pilot-daemon`,
or under `daemon/current` in another data directory. Commands it tells you to
run about a provider, in the doctor, a sign-in or a thread's error, name it by
that path. Any other copy goes by its bare name, and the desktop app's own
errors name only Settings.

## Daemon as a systemd service

On Linux x86_64 or aarch64 with systemd, the daemon installs and updates
from this repository's GitHub releases over direct HTTPS (no GitHub CLI
required; falling back to `GH_TOKEN`, `GITHUB_TOKEN`, or `gh` only when GitHub
won't serve the release without authentication). Every executable is verified
against the updater key.

`install.sh` reads the channel (`RIVER_PILOT_CHANNEL`, default `release`), reads
the channel's pointer release, downloads the build's
`river-pilot-installer-linux-<arch>` (`x86_64` or `aarch64`), verifies its
minisign signature against the updater key, installs it to
`~/.local/bin/river-pilot-installer`, and runs
`river-pilot-installer install --daemon --channel <channel>`, or `river-pilot-installer
heal --daemon` with `RIVER_PILOT_DAEMON_COMMAND=heal`, which never re-enables
disabled updates or retries a rejected build. It needs `curl` and `minisign`.
The installer reads the same pointer and manifest, downloads
`river-pilot-daemon-linux-<arch>.tar.gz`, verifies it against the manifest's
`linux-<arch>` signature, unpacks it under
`~/.local/share/river-pilot/daemon/<build>`, checks that `river-pilot-daemon --version`
runs, points `current` at it, and writes `river-pilot-daemon.service` and the
hourly `river-pilot-installer-heal.timer` under `~/.config/systemd/user`. The timer
fires at a fixed second of each hour taken from a hash of the hostname and
home directory, so hosts that upgrade together do not restart, and resume
their threads with cold prompt caches, in the same second. A build is
kept once `systemctl --user` reports it `active (running)` with no restarts
for 30 seconds; otherwise `current` goes back to the previous build and the
failed build is not retried automatically. Before heal restarts a running
daemon into a newer build, it waits up to 30 minutes, polling `river-pilot-daemon
status` without the installer lock, for a moment when no agent turn runs on
that daemon (`threads.turns`; peers' replicas do not count). At such a moment
it upgrades, at any hourly check. If turns still run when the 30 minutes end,
it restarts the daemon under them only if its last restart under running
turns was six hours ago or more, less ten minutes so the hourly check six
hours later is not held by the seconds between a check and the restart it
records (`upgraded` in the installer's state, which an upgrade at an idle
moment leaves alone); otherwise it keeps the build
staged and tries again at the next hourly check. A restart that finishes an
interrupted update, or repairs the daemon, counts as one under running turns
when a turn runs then. Once no turn runs, it drains the daemon (`river-pilot-daemon
drain`) so none starts before the restart: a message sent meanwhile waits in
its thread's queue, as it would for a busy thread, and the restarted daemon
starts it, or the drain's end does if no restart follows. A turn that started
just before the drain is a running turn like any other: before the deadline
it holds the upgrade and the drain ends; at the deadline the six-hour rule
decides. A drain lasts only while heal holds it: it ends the moment heal ends
it or exits, however it exits. A daemon too old to drain is restarted as
before, after one more status read to tell whether a turn started; a drain
that fails otherwise holds the upgrade, like a running turn, until the busy
wait's deadline. The unit's `TimeoutStopSec=120` bounds the
stop, and the installer waits 150 seconds for `systemctl --user restart`.
`river-pilot-installer status` prints the state.

## Tool commands and memory

On Linux with a systemd user manager, each shell tool command runs in its
own transient scope, `river-pilot-tool-<id>.scope`, in a slice of its own,
`river-pilot-tools-<key><id>.slice`, under `river-pilot-tools.slice`:
`systemd-run --user --scope`. The command's slice counts the OOM kills in
the scope after the scope is gone, until the daemon has read the count and
stopped it; `<key>` names the daemon by its data directory, and a daemon
stops the empty slices with its key that a run before it left when it
starts. At startup River Pilot sets the shared slice's
`MemoryHigh` to 80% and `MemoryMax` to 90% of RAM with `systemctl --user
set-property --runtime`. A runaway build is then reclaimed, throttled, and
OOM-killed inside the slice: the kernel never charges it to
`river-pilot-daemon.service`, and the tool result ends with `Error: killed by OOM
(memory limit N GB, ...)`. A running command never outlives the daemon that
started it. Each scope has `BindsTo=` and `After=` on the daemon's unit, so
stopping the unit or a crash stops its scopes first. At startup the daemon
writes a runtime drop-in,
`/run/user/<uid>/systemd/user/river-pilot-daemon.service.d/50-river-pilot-tool-scopes.conf`,
whose `ExecStartPre=` stops every tool scope still bound to the unit, so every
later start waits until the old commands are gone, whichever build it runs;
`systemctl restart` alone does not stop bound units. If a scope's cgroup still
exists after the stop because it holds only processes the user manager cannot
signal (for example, a `root` process started via `sudo`), `ExecStartPre=` logs
a warning and lets the daemon start instead of looping indefinitely, while still
failing closed if any signalable or unreadable process remains (same-user
processes the kernel cannot terminate, such as one stuck in uninterruptible
sleep `D` state, still pass `kill -0` and block the start). Before starting or
restarting the daemon unit, the updated installer and SSH remote launcher
refresh any known older runtime drop-in and reload `systemd --user` (without
downgrading a hook written by a newer daemon). Because an older installer's
hourly heal promotes its replacement only after the daemon stays up, a host
already wedged on the older hook beside a surviving `root` process cannot
recover through that timer alone; recover it by running the current `install.sh`
(or `river-pilot-installer install --daemon` with the updated helper), running
`river-pilot daemon install <host>` from an updated client, removing the drop-in
and running `systemctl --user daemon-reload`, or rebooting. A daemon not run by
a unit relies on a watcher in each scope, in its own session, that SIGKILLs the
scope once the daemon's pid is gone. The installed unit also sets
`OOMPolicy=continue`, so an OOM kill of anything still in the daemon's own
cgroup does not stop the daemon. Without a user manager (macOS, most containers)
tool commands run in River Pilot's own process tree, and River Pilot logs why
once at startup.

`just daemon` cross-compiles the daemon for Linux x86_64 and aarch64 with
`cargo-zigbuild` into `~/.local/share/river-pilot/daemon-dev`, where `just dev`
points `RIVER_PILOT_DAEMON_DIR`; the desktop bundle ships them under
`Resources/daemon/`.

## River Pilot CLI

`river-pilot-daemon cli` drives River Pilot from a shell, as you: list, start, message,
and wait on threads, talk to your Chief of Staff, read the Status Board and
Needs you, answer questions and approvals, move, retire, and search
threads, and send any action the window can. On a Mac it is `river-pilot daemon
cli`. It is a mode of the daemon's binary, so it ships and updates with it
and every other `river-pilot-daemon` command is unchanged.

On another machine, such as one an agent runs on, `cli setup` installs
`~/.local/bin/river-pilot`, a wrapper that runs the CLI on the River Pilot machine over
ssh with your SSH access, passing arguments, stdin, and the exit code
through:

```sh
ssh vm-ada .local/share/river-pilot/daemon/current/river-pilot-daemon cli setup vm-ada | sh
river-pilot thread list
river-pilot thread new "Fix the flaky test" --cwd /home/ada/code/repo --wait
river-pilot chief "What is blocked today?" --wait
river-pilot thread list --watch                            # the thread list, kept on screen for a terminal pane
river-pilot chat                                           # the threads and a conversation, on the whole terminal
river-pilot chat <thread> --plain                          # line by line; a thread by id, start of an id, or title
river-pilot chat --cwd /home/ada/code/repo                 # the first message starts a thread there
river-pilot act set_title id=<thread> title="New title"   # any window action by name
mkdir -p ~/.claude/skills/river-pilot-cli && river-pilot skill > ~/.claude/skills/river-pilot-cli/SKILL.md   # the agent skill, here
```

### River Pilot TUI

`river-pilot chat` is River Pilot TUI, the terminal user interface of River Pilot: the River Pilot
window, in your terminal. It is a client of the same daemon, so a thread shows
in the window and here, and you can continue it in either. On a terminal it
uses the full screen:
the threads are in a sidebar on the left, the conversation with the selected
thread is on the right, and the message box is below the conversation.

- All threads that you started are on one level. A thread that another thread
  started, or that works for another thread, is one step to the right below
  that thread, together with its mark.
- The mark of a thread moves while the thread works, or while a thread below
  it works. The mark is `○` while the thread rests.
- A thread that cannot continue shows the reason after its name: asks you,
  waits for approval, paused, failed, disconnected or killed. Its mark is `?`
  if it waits for you and `✗` if it failed.
- The name is green for a thread that works, yellow for a thread that waits
  for you, and red for a thread that failed. A thread that another thread
  started is cyan while it rests. A thread with unread output is bold.
- Below each name are the model, the effort, and the tokens that the context
  of the thread holds in its window, for example `Kimi-K3.1-Pro · high ·
  39.5k/1M`. The chat reads the tokens again after the thread was used, and
  each five seconds while the thread works.
- Tab and Shift-Tab go through the threads, and the sidebar scrolls to keep
  the selected thread in view. The first row, or Ctrl-N, is a new thread that
  the first message starts. Ctrl-N starts it on this machine, or on the host
  of `--host`.
- Ctrl-T starts a new thread on a machine that you select: this machine or a
  host that is linked to it. Select the machine with Up and Down, and press
  Enter. Esc keeps the open thread. The list is read each time, and Ctrl-R
  reads it again. Two machines with the same name show with the start of
  their ids. A target that does not answer shows with the reason.
- Enter sends the message. Ctrl-J starts a new line, and so do Alt-Enter and
  Shift-Enter in a terminal that tells them from Enter. The message box grows
  to a maximum of six lines.
- Left and Right move the cursor in the message, and with Ctrl or Alt they
  move by a word. Home and End go to the ends of the line. Backspace, Delete
  and Ctrl-W delete at the cursor, and Ctrl-U deletes the message.
- `/c` sends the message "check", and `/c and fix it` adds the text after it.
  You can change it, and make short lines of your own for a message that you
  type often: `/alias c check the status` makes `/c` send "check the status".
  `/alias` lists the short lines, and `/unalias c` removes one. They are kept
  in `chat-aliases.toml` in the River Pilot settings folder, and they work in the
  full screen and in the line chat. A short line cannot have the name of a
  chat command, such as `/exit`. Deleting local history keeps them, and a
  full reset removes them.
- To copy text, select it with the terminal. On a Mac, hold Option and drag
  the mouse, which selects a block and leaves the sidebar out. The line below
  the message box shows this.
- A line above and a line below the message box set it apart. Each message
  that you sent has a line above and below it in the conversation.
- The prompt `❯`, and `┆` on each next line, show what Enter does: cyan for a
  message, green while the thread works, and yellow for an answer or a
  selection.
- Esc stops the running turn. PgUp and PgDn scroll. Ctrl-C leaves, and the
  threads keep working.
- A question shows with numbered options, and an approval shows its full text
  and `1. Allow 2. Deny`. The line that you type is the answer, as in the
  line chat below.
- A question that does not hold its thread, from a persistent thread or a
  thread that acts for you, shows in the conversation. Ctrl-A selects it for
  an answer, and Esc gives it up.
- The conversation shows the latest 100 items of a thread.

A new thread asks for its model first. `river-pilot chat` also asks at the start, if
you give no thread and no `--model`. The screen lists the models that River Pilot
offers. Type text to make the list shorter, select a model with Up and Down,
and press Enter. Then select one of the efforts of that model. Esc keeps the
model of the command, or the River Pilot default. Ctrl-O changes the model of the
open thread in the same way. The message that you write stays while you
select a model.

The list comes from the host where the thread runs, or where the new thread
starts. If the list cannot be read, the screen gives the reason, and Ctrl-R
reads the list again.

A daemon from before `models_routed` cannot give the list of a host that is
linked to it. For a host that it links through ssh, the chat then asks that
host directly through ssh, with the host name as the destination. It does so
only for the daemon on this machine, and it shows the list only if the host
that answers has the id of the linked host. The chat waits at most 60
seconds for that host; past that, the screen gives the reason, and `--model`
gives the model.

Ctrl-V attaches the picture on the clipboard to the next message, and River Pilot
keeps it as an attachment at once, as the window does. A file that you drop
on the terminal, which types its path, is attached too, and so is a path you
paste: a terminal types a dropped file as its path, so the two look the same.
Such a file is read and kept only when you send the message, and only if its
mark is still in it, so a path pasted by mistake sends nothing when you delete
its mark. A file that is gone or cannot be read by then leaves the message in
the box with the reason; none of it is sent. Each file shows as a mark such as
`[Image #1]` in the message box until you send the message. If you delete the
mark, the file does not go with the message. A file stays with the thread
where you attached it. River Pilot keeps it on the host where that thread runs, or
where the new thread starts. A file or picture larger than 20 MiB, the most
an attachment can hold, is refused before it is read or sent.

A message whose files are being kept goes as you entered it, once they are.
Until then, what you type is the next message: Enter does not send it ahead
of the one waiting, and you cannot change threads. Esc takes the waiting
message back into the box, unsent, for a host that does not answer. While a
question or an approval asks for an answer, Esc stops the turn first, as it
always does there, and the waiting message comes back to the box too, so it
does not send the stopped work on.

A `chat-aliases.toml` that cannot be read does not stop the chat: it starts
with the built-in short lines only, says why, and leaves the file as it is
until it reads again.

The clipboard is the clipboard of the machine where the chat runs. The chat
reads it with `osascript` on a Mac and with `wl-paste` or `xclip` on Linux.
While it reads, the screen goes on; a clipboard that does not answer is
waited for until you press Esc or Ctrl-C, which ends the program reading it
and cancels the paste without leaving the chat.

`/exit` leaves the chat, and the threads keep working. Type it as a message,
in the full screen or in the line chat. In the line chat, it also works at a
question or an approval, and then no answer is sent.

With `--plain`, in a pipe, or through the ssh wrapper, which has no terminal,
`river-pilot chat` prints lines.

- The thread is an id, the start of an id, or a title. Without a thread, the
  first message starts one. The command then takes the `--host`, `--cwd`,
  `--title`, `--model`, `--effort`, `--worktree` and `--branch` options of
  `thread new`.
- Each line that you type is a message. As Enter does in the window, it starts
  a turn on an idle thread and joins a running turn.
- The chat first prints the title, status, host, model and effort of the
  thread, and its latest messages.
- While the thread works, the chat prints its reasoning and its tool calls
  when the host records them, and its reply while the model writes it. The
  chat asks the host a maximum of ten times a second.
- A question prints with numbered options. Type a number, several numbers as
  `1, 3`, other text as the answer, or an empty line to skip the question. For
  an approval, `1` allows and `2` denies.
- `/stop` stops the running turn. At a question or an approval, `/stop` stops
  the turn and sends no answer. An empty line shows what is new.
- While the chat waits for a line, it looks at the thread one time a second.
  It prints work that a different client started. It asks a question or an
  approval that holds the thread or work that the thread handed out.
- An approval shows its full text before you can allow it. If the chat cannot
  read the full text, you can only deny the approval there.
- `/threads` lists the live threads. A thread that another thread started, or
  that works for another thread, is below that thread. `/thread <thread>`
  changes the chat to a different thread, and the thread that you leave keeps
  working.
- A line that starts with `+` tells you when a thread starts. It also tells you
  when one of these threads changes state (is running, finished its turn,
  asks you, waits for approval, is failed): a thread that started after the
  chat, a thread that works for the thread of the chat, and a thread that the
  chat talked with before.
- `/watch <thread>` also prints the completed tool calls and replies of that
  thread, until `/unwatch <thread>`. Each line starts with the first eight
  characters of the thread id, in brackets. At the prompt, these lines and the
  `+` lines come one time a second while such a thread works.
- `/help` lists these commands.
- At the end of input, the chat leaves after the reply is complete, so `echo
  "…" | river-pilot chat <thread>` prints the reply. Ctrl-C leaves immediately. The
  thread keeps working.
- On a Mac the command is `river-pilot daemon cli chat`.

`river-pilot thread list --watch` keeps the thread list on the screen, for a
terminal pane, until Ctrl-C. Each thread is below the thread that started it
or that it works for. Each line shows the status, the first eight characters
of the id, the title, and the reason if the thread cannot continue. The list
is drawn again only when it changes. The filters of `thread list` apply.

For an agent that keeps skills as plain memory files, `river-pilot skill --memory`
prints the skill without its frontmatter, opening with when to use it. The
River Pilot machine needs a build with the CLI.

A daemon shows and acts on the threads of every host linked to it, so one
River Pilot machine reaches them all. `river-pilot target add <host>` adds an ssh
target the CLI reaches through that daemon's own `link` bridge (as host
links do, so Tailscale SSH needs no socket forwarding); with several,
threads are merged and each call goes to the target that owns its thread.
One connection carries all of a command's calls.

Named commands cover threads, the Chief of Staff, the Status Board, Needs
you, search, and warps; `river-pilot act`, `workflow`, `backend`, and `call` send
any other action, workflow operation, backend method, or session request by
name, exactly as the window does, with fields as `key=text`, `key:=json`,
`key=@file`, or `key=@-` (stdin, which keeps tokens out of arguments).
`--json` prints JSON; `--key` makes a retried `thread new` or `thread send`
the same request. `--wait` follows the request (`backend request_status`)
and exits 0 with the reply, 1 when it failed or was stopped, 2 when the
thread waits for you, or 3 at `--timeout`; 69 means River Pilot is unreachable or
too old, 70 that it refused the call.

## Events from scripts

`river-pilot daemon send` (on a Linux host,
`~/.local/share/river-pilot/daemon/current/river-pilot-daemon send`) posts an event into
a thread from a script on the same machine, such as a cron job or a systemd
timer run as the daemon's user, the way `warp send` messages one thread from
another:

```sh
# a cron job or systemd timer that relays an alert file
~/.local/share/river-pilot/daemon/current/river-pilot-daemon send --thread 0b5f4c1e-9a7d-4a43-8d0e-3c1b2a9f6e10 \
  --from disk-alerts --kind blocker < /var/run/alerts/latest.txt
# {"thread":"0b5f…","event":"7c2e…","from":"script:disk-alerts","kind":"blocker"}
```

The text is the last argument or stdin (`-` or no argument), at most 64 KiB.
The thread reads it at its next model call as a peer event from
`script:<label>` (`script` without `--from`), and an idle or persistent
thread wakes for it. It is not a user message: it starts no request and
carries no user authorization. `--kind` is `message` (the default) or
`blocker`. The command talks to the running daemon's control socket, so only
the local user can send, and it exits non-zero when the daemon is not
running or the thread is missing or retired. A thread this host shows from a
linked host gets the event once that link is up.

## Links into River Pilot

A `river-pilot://` link opens River Pilot at a thread, and at the question in it that
waits on you, so a page or a script can offer an **Answer in River Pilot** button:

```text
river-pilot://thread/<threadId>
river-pilot://thread/<threadId>?question=<questionId>
river-pilot://thread/<threadId>?need=<needId>
```

- `threadId` is the thread's id: `threadId` in `read_thread`'s `state` view,
  or a Needs-you item's `threadId`.
- `questionId` is the question item's id, the one `answer_question` takes:
  `pendingQuestion.id` in the `state` view, the `question.id` of a decision in
  `needsHuman`, or the `itemId` of a blocking question's Needs-you item (`kind:
  "question"`). It is not the id of one question inside the batch.
- `needId` is a `needsHuman` item's `id`, such as
  `decision:<threadId>:<question>`. It holds colons and text, so
  percent-encode it, as `encodeURIComponent` does.

Opening a link brings River Pilot forward, or launches it, selects the thread and
opens it at the question with its answer box focused, as a Needs-you card
does. A link that names a Needs-you item without a question opens the thread
at what declared it. A link that comes while River Pilot starts waits until its
threads have loaded. A thread on a linked host opens the same way. When a
link cannot go where it points, River Pilot goes as near as it can and says why on
the status bar's line: an unknown thread opens the **Status board**, a retired
thread or a question already answered, dismissed or missing opens the thread,
and a malformed link opens nothing.

A link only navigates. It never answers, sends, approves or changes anything,
and puts no text in the answer box, so River Pilot follows one without asking: the
worst a link can do is change what is on screen. Browsers still ask before
they hand a page's link to an app. The app registers the scheme on macOS
(`CFBundleURLTypes` in the bundle) and on Linux (`x-scheme-handler/river-pilot` in
the menu entry the installer writes); on Linux a link opened while River Pilot runs
goes to the running window. If two apps on one Mac claim `river-pilot://`, macOS
does not define which one gets a link; the user's default handler,
set with `LSSetDefaultHandlerForURLScheme`, decides it.
