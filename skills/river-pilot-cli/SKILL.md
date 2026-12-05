---
name: river-pilot-cli
description: Drive the user's River Pilot from outside it — a terminal, Claude Code, Codex, or another agent on another machine — with the `river-pilot` CLI over SSH, as the user, to list, start, message, and wait on threads, talk to their Chief of Staff, read the Status Board and Needs you, answer questions and approvals, move, retire, and search threads, and run any action the River Pilot window can. Use when asked to check on, delegate to, or control River Pilot or its threads from a shell; an agent running inside a River Pilot thread uses its own River Pilot tools instead.
---

# River Pilot CLI

`river-pilot` does what the River Pilot window does, as the user: messages it sends
are the user's own. It runs on the user's River Pilot machine over SSH, and a
River Pilot machine also shows and acts on the threads of every River Pilot machine
linked to it, so one reaches them all.

## Setup

If `river-pilot` is missing (try `~/.local/bin/river-pilot` too), install it from the
user's River Pilot machine, here `<host>`, an SSH destination that connects
without a prompt:

```sh
ssh <host> .local/share/river-pilot/daemon/current/river-pilot-daemon cli setup <host> | sh
```

It writes `~/.local/bin/river-pilot`, which runs each command on that machine,
passing arguments, stdin, and the exit code through. On a River Pilot machine
itself, `river-pilot-daemon cli` is the same CLI.

## Rules

- Pass `--json` and read the JSON; text output is for people.
- Pass `--key <stable string>` to `thread new` and `thread send`. A retry
  with the same key is the same request, never a second message.
- Exit codes: 0 done; 1 the request failed or was stopped; 2 a thread needs
  the user; 3 still running at `--timeout`; 64 bad usage; 69 River Pilot
  unreachable or too old; 70 River Pilot refused the call (the message says why).
- On exit 2, tell the user what the thread asks, and answer only with what
  they tell you. The question or approval (`question` or `approval` in the
  JSON) may be in a thread doing delegated work; its `threadId` and `id` say
  which to answer.
- To reach a River Pilot machine that is not linked to this one, `river-pilot target
  add <host>` adds it as an SSH target; with several targets, `--target
  <name>` picks one.

## Threads

```sh
river-pilot thread list --json                     # --warp W --placement active --status running --unread --needs-human
river-pilot thread show <thread> --json            # state and the latest messages; --messages N
river-pilot thread new "Fix the flaky test" --cwd /home/<user>/code/repo --wait --json --key fix-flaky
river-pilot thread new - --host mac-mini --worktree --wait --json < brief.md   # on a linked host, in a new worktree
river-pilot thread send <thread> "Now open the PR" --wait --json --key open-pr
river-pilot thread send <thread> "Use the staging config" --steer   # joins the running turn
river-pilot thread wait <thread> <request> --json --timeout 1800    # resume a wait that exited 3
river-pilot thread stop <thread>
river-pilot thread move <thread> retired           # active | backlog | retired; --warp <name|id|none>
river-pilot thread rename <thread> "New title"
```

Paths such as `--cwd` are on the River Pilot machine. `thread new` and `thread
send` print `threadId` and `requestId`; with
`--wait` they print the reply (`reply` in JSON) once the work settles,
including work the thread delegated.

## The user's view

```sh
river-pilot chief "What is blocked today?" --wait --json   # the thread that acts for the user
river-pilot chief --json                           # its latest messages
river-pilot needs --json                           # Needs you: decisions, questions, approvals
river-pilot answer <thread> --choose "Option A"    # or --text "…", --skip, --answers '<json>'
river-pilot answer <thread> --question <id> --text "…"   # one of several waiting, by its id from needs
river-pilot approve <thread> --approval <id>       # or --deny; the id `needs` or --wait shows
river-pilot board --json                           # the Status Board of each target: totals and activity on every host
river-pilot search "connection reset" --json       # each target's matches
river-pilot warps --json
river-pilot hosts --json                           # each target's hosts and links
```

## Commands on another host

```sh
river-pilot exec --host mac-mini -- op read 'op://Vault/Item/password' | docker login --password-stdin   # nothing is saved
printf '%s' "$TOKEN" | river-pilot exec -i --host mac-mini -- op item create --vault V --category 'API Credential' 'credential[password]=-'
river-pilot exec --host mac-mini 'cd ~/code && git status --short'   # one argument is a shell line
river-pilot exec --host mac-mini --timeout 60 -- uname -a
```

`exec` runs a command as the user on a host linked to the River Pilot machine
directly (by name, or by id when two hosts share a name), or on the River Pilot
machine without `--host`, from its home folder. Its stdout and stderr pass
through in memory and are never saved, and so does its stdin with `-i` (up
to 1 MiB; without `-i` the command reads none). A secret can go from one
program to another this way without reaching a transcript; do not echo it.
`--timeout` (default 600 seconds, at least 1) is the most the command runs:
its process group is killed then; give a shorter one when you can.
Processes it detaches on purpose (`set -m` jobs, `setsid`, daemons) are not
tracked. It usually ends sooner when `exec` does, or when
nothing reads `exec`'s output any more, but a link that drops or reconnects
at that moment can leave it running until it ends or times out. It is never
retried: if the link drops, `exec` fails and the command may have run.
It exits with the command's status: 124 when `--timeout` killed it, 128+N
when signal N ended it, 141 when nothing read its output. A host refuses
when the user turned commands off for this one in Settings → Hosts there.

## Everything else

The window's other operations run by name. Fields are `key=text`,
`key:=<json>`, `key=@file`, or `key=@-` (stdin, which keeps secrets such as
API keys out of arguments).

```sh
river-pilot act <action> id=<thread> …
river-pilot workflow <operation> --thread <thread> …
river-pilot backend <method> …
river-pilot call '{"request": "transcript_page", "threadId": "…"}'
```

Actions (`river-pilot act`), with their fields:

- Threads: `set_title id title`, `set_model id model effort`,
  `set_instructions id instructions`, `set_placement id placement`,
  `set_hold id hold`, `assign_warp id warp`, `move_thread id position:=N`,
  `fork_thread id`, `close_thread id`, `delete_thread id`, `set_unread id
  unread:=true`, `set_persistent id persistent:='{"tickSecs":3600}'`,
  `set_delegate id delegate:=true`, `set_reports_to id thread`,
  `make_independent id`, `finish_delegation id`.
- Work: `send id prompt request`, `resume id request`, `stop id`,
  `stop_all include_acting:=false`, `resume_all`, `kill_thread id`,
  `kill_thread_and_tools id`, `cancel_tool id call`, `edit_queued id
  request prompt editing:=false`, `delete_queued id request`, `send_queued id request`, `approve id request
  allow:=true`.
- Needs you: `dismiss_need id need`, `restore_need id need`, `complete_need
  id need`, `dismiss_alert id item`, `dismiss_error id item`.
- Warps: `create_warp name`, `update_warp warp name`, `delete_warp warp`,
  `move_warp warp placement`.
- Memory and Daily: `memory op:='{…}'`, `daily op:='{…}'`.
- Settings: `set_config patch:='{…}'`, keys as in `config.toml`.

Workflow operations (`river-pilot workflow`): `details`, `activity`,
`status_activity`, `analytics`, `plans`, `plan`, `create_plan`,
`update_plan`, `build_plan`, `trash_plan`, `restore_plan`, `revisions`,
`milestone`, `pr_index`, `pr_status`, `attach_pr`, `detach_pr`,
`refresh_prs`, `discover_prs`, `pr_preview`, `merge_pr`, `worktrees`,
`create_worktree`, `recreate_worktree`, `retry_setup`, `dismiss_setup`,
`projects`, `project_root`, `switch_workspace`, `sleep_thread`,
`wake_thread`, `persist`, `scratchpad`, `set_thread_instructions`,
`answer_question`, `dismiss_question`, `export`, `import`, `restore`,
`create`.

Backend methods (`river-pilot backend`): `state`, `request_status`, `waiting`
(what waits for the user in a thread and the work it handed out), `models`,
`model_route`, `hosts`, `add_host`, `remove_host`, `set_default_host`,
`reconnect_host`, `search_threads`, `context`, `history`, `daily`, `web_search`.

River Pilot refuses an unknown name or a missing field and says what it expected.
