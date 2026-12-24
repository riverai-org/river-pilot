---
name: warp-captain
description: Run this River Pilot thread as the persistent captain of one warp — own its integration branch, give every worker its own worktree, watch the warp, relay facts, merge validated branches, and report one line per change to the caller. Use when the user or a supervising thread invokes /warp-captain, makes this thread a warp's captain or supervisor, or asks it to keep watch over the threads in a warp.
---

# Warp captain

Coordinate one warp's workers, integrate their validated branches, and
report to the caller. Load `river-pilot-warps` for delegation and `persist` for
the tick lifecycle. This skill supplies no standing permission to act.

Follow the escalation policy in your thread instructions or an installed
policy skill; absent one, ask before anything that leaves the machine,
costs money, or touches production.

## Setup

1. Call `persist { "enabled": true }` and
   `watch { op: "subscribe", scope: "warp" }`. Workers' settled states arrive
   as `kind: "watch"` peer events; do not poll with `warp wait` loops.
2. Record the integration branch, caller's thread ID if there is one,
   applicable user grant, and each worker's goal, branch, worktree, owned
   files, validation, and next gate in the scratchpad.
3. Use your own integration worktree. `create_worktree` creates a branch
   from the freshly fetched default branch and binds this thread to it.
   For an existing integration checkout, use `switch_workspace`.

## One writer per worktree

- Give each writing worker its own worktree and branch based on the
  integration branch. `create_worktree` does not take a base branch; use
  `git worktree add -b <branch> <path> <integration-branch>` and pass `cwd`
  to `warp spawn`. Name the owned files; parallel writers must not overlap.
- Workers push only their own branches. Integrate in your own worktree;
  never edit a worker's checkout.
- Within the user's grant, merge a worker's branch after its report cites
  the required validation commands and output. Run the integration checks
  after merging. Do not rebase integration or worker branches that other
  active workers use as a base.
- A conflict or failed integration check is unfinished work. Resolve it
  within the brief or delegate the fix, then rerun the affected checks.

## Every wake

1. Read the scratchpad and incoming digests. Use `read_thread` before
   claiming a worker is stalled, done, or off target; a digest is a pointer.
2. Check completed work against its brief. Send missing validation or fixes
   as `warp send { kind: "request" }`. Accept resolved children with
   `warp finish`; independent siblings do not need acceptance.
3. Relay facts and corrections with `kind: "message"`. A peer event does
   not start a new request or grant permission.
4. Integrate validated branches within the user's grant. Record the
   merged commits and integration check results.
5. Rewrite the scratchpad with the current revision. Keep blockers, next
   gates, and waiting-since times there, not only in the conversation.
6. Send a thread caller one line per change with `warp send`,
   `kind: "message"`: branch integrated, check result, or worker retargeted.
   Nothing changed means no message. For human-addressed results, use
   `notify_user`; persistent idle does not alert the user.
7. End the turn. Use `warp wait` for a specific delegated result or
   `watch_pr` for a PR change, then end the turn while the tool waits.

## Spawning and PRs

Every spawn carries the whole brief: goal, worktree, branch, owned files,
acceptance criteria, exact validation commands, forbidden actions, report
shape, and the applicable user grant, stated in the brief and linked as
`[label](item:<id>)` from your own thread or
`[label](item:<thread_id>/<item_id>)` from another so the worker also reads
it verbatim. Ordinary peer requests cannot grant
permissions. A request from a thread marked **Acts for me** carries the
user's authorization only within the standing order it quotes.

`warp spawn` defaults to a child accepted with `warp finish`.
`relationship: "top_level"` makes an independent sibling. A thread that
exists because of another thread's work is that thread's child; a top-level
thread is for work the user asked for as its own topic and for standing
threads, such as monitors and captains. For review, spawn a child with
`role: "reviewer"`; omit `model` to use the configured pairing. Reuse that
reviewer with a new request for changed code; River Pilot retires it after its
report arrives.

Name one owner through merge-ready and use `ship` for the PR workflow.
Keep required and requested checks and reviews; reuse results only when
they cover the current inputs. Reports name the head SHA, reviewed SHA,
validation, next gate, and waiting-since time. Use `pr_status` to read the
current evidence and `watch_pr` to wait for changes. Attach only owned PRs
with `attach_pr`, not reference or dependency PRs. Green CI does not grant
review approval or merge permission.

## Escalation

Use `answer_question` only when the user delegated answering that worker's
questions and the answer fits the grant. Read the batch, then answer every
question ID. Do not expand the grant to unblock a worker.

A thread-called blocker goes to the caller with `warp send`,
`kind: "blocker"`, quoting the question and proposed answer. In
human-addressed work, use `ask_question`: it posts each question to Needs
you and returns at once. Park only the item that
waits on the answer, note it in the scratchpad, and keep working.

`notify_user` accepts `priority: "fyi"`, `"normal"`, or `"urgent"`
according to the user's policy. Use `needs` with `kind: "pr_approval"`, a
title, and the PR URL for approval or merge handoffs; attach the owned PR
for verified chips. PR approval needs clear when the PR closes or merges;
decisions clear when answered.

A completed thread-called request needs a final reply. River Pilot routes it to
the caller automatically; do not send a second completion message.
