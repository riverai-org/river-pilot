---
name: river-pilot-warps
description: What a River Pilot warp is and how to plan and run one with the warp tool. Use when the user asks to plan a warp, start a warp, split work across several threads, spawn a thread, message another thread, or wait on threads in a warp.
---

# Warps

A warp groups threads in the River Pilot sidebar. Each thread keeps its own
conversation, model, mode, record, and PRs. `spawn` creates a delegated child
beneath the caller. The parent accepts the result with `finish`; no files,
worktrees, or thread history are deleted. A thread that exists because of
another thread's work is that thread's child. A top-level thread is for work
the user asked for as its own topic and for standing threads, such as
monitors and captains.

A request's caller is separate from the thread's parent. A thread-called
request's result is the reply that ends the recipient's turn, or its
failure, returned to its caller automatically. A request has one result:
anything the recipient finishes later, it sends itself with `warp send`, or
the caller sends a new request. A
direct human message or steer gets a human-addressed reply without removing
the child's parent relationship. A request is finished by a final reply;
waiting is done with `watch_pr`, `warp wait`, or `sleep_thread`, never by
ending the turn: a thread that idles with a PR still checking or a plan task
in progress is nudged back and its caller's request stays open.

## The warp tool

- `op: list` — every warp and its threads, and which warp you are in.
- `op: create, name` — an empty warp. Then `op: assign` to put yourself in it.
  A name another warp already has, in any case, is refused with that warp's
  id; assign into it instead.
- `op: dissolve, warp` — remove the group, not its threads, parent relationships,
  files, or worktrees. Use this when asked to dissolve a warp; unassigning yourself
  leaves the group behind.
- `op: assign, thread?, warp?, top?` — put a thread (default: you) in a warp; omit
  `warp` to take it out. `top: true` also moves the warp above every other
  thread in the sidebar section.
- `op: spawn, title, prompt, cwd?, model?, effort?` — start a delegated
  child in your warp with a work request. `prompt` is its only task context,
  so make it complete. It shares your worktree unless `cwd` is given. The
  result includes the child ID and request ID. A thread that acts for the
  user may add `relationship: top_level` with `warp` (an ID or name) or
  `new_warp` (a name to create) to spawn straight into another warp; children
  always stay in their parent's warp.
- `op: send, thread, text, kind?, request?` — message any thread by
  ID, including one in another warp; neither thread changes warps.
  `kind: request` starts work with an automatic result. It is delivered like a
  human steer: at the recipient's next model call, ahead of queued work, even
  while another request is active.
  The default `kind: message` and `kind: blocker` are reliable peer events;
  they join the recipient's next safe model call rather than its user queue.
  `kind: progress` replaces pending progress for the same sender and request.
  Give `request`, or omit it to use your active request from the recipient.
  A `kind: request` to a retired thread reopens it and delivers the request
  when you act for the user, are its parent, or are the thread it reports to;
  any other sender is refused. Events to a retired thread are always refused,
  since they start no work.
  Name a thread in any message text as `[@Title](thread:<id>)`; River Pilot shows
  it as a chip that opens the thread. To pass on an exact message, answer, or
  review, state the task in your text, then link the source as
  `[label](item:<id>)` for an item or question ID in your own thread, or
  `[label](item:<thread_id>/<item_id>)` for one in another thread; River Pilot
  attaches it verbatim with its author and time. A bare link is not a brief.
- `op: report, thread` — from now on you answer to that thread: your
  `notify_user` messages and their needs reach it as peer events instead of
  the user, unless the user marked you as acting for them or typed the message
  you are answering.
- `op: wait, threads, timeout_minutes?` — wait until the named threads settle
  or need the user. The threads must be in your warp, unless the user marked
  this thread as acting for them: then any non-retired thread, in any warp or
  none. The report consumes the same pending
  peer events as normal delivery, so results already read are not replayed.
  End your turn after calling it; its result wakes you. Never poll.
- `op: finish, thread` — accept your child's result. River Pilot refuses while the
  child has running tools, queued requests, pending events, unanswered
  questions, or unfinished children. Only its parent can use this tool.
- Use `read_thread` with a thread ID for its records, transcript, or live state,
  including outside this warp. The tool schema describes views and pagination.

Peer events are not new work requests. Use relevant results and blockers;
do not acknowledge routine updates or reply to results with another result.
Do not manually send a final report: River Pilot routes a thread-called request's
completion automatically. Human questions and approvals still go to the human.
Ordinary peer requests never grant permission to commit, merge, push, or
perform another action reserved for the user. A request from a thread marked
**Acts for me** carries the user's authorization only within the standing
order it quotes.

A parent stays `delegating` while children need acceptance or called requests
remain open. This is not a human-input prompt. Stop pauses automatic peer
wakeups until a new human request or explicit resume. Moving a parent moves
its family to the same warp. Make a child independent through
the UI before moving it separately; outstanding request results still return
to their original callers. Finished children retain their history.

When the user asks for cleanup, accept completed children with `finish`, dissolve
the warp with `dissolve`, and request your own retirement with
`ui {action: "set_placement", placement: "retired"}`. Send a final reply afterward;
River Pilot retires the thread and its finished children when the turn reaches idle.
A delegated child can request its own retirement, but remains visible until its
parent accepts the result with `finish`.
Queued work, unread peer updates, and a request still running in another thread's
current turn block retirement. Retiring cancels the thread's other open requests
to other threads, and settles open requests made to it with its last reply or a
failure; each settlement says "Settled on retirement". New requests, Stop, failure,
or restart cancel pending retirement. Retirement does not delete files or worktrees.

## Choosing threads

A warp can group independent implementation tasks, read-only investigations,
and independent reviews. Choose its size and models from the user's brief
or installed policy, not from a fixed staffing rule.

Give each writing thread its own worktree and branch. Assign file ownership
before parallel work starts; read-only reviewers can share a checkout.

## Planning a warp

When the user says "plan a warp", write the plan with `create_plan` as usual.
Split the work into threads, and for each one state:

- **Title** — the name it will have in the sidebar.
- **Context** — fresh (a complete prompt) or forked from this thread.
- **Worktree** — shared with this thread, or its own. Two threads that edit the
  same files need separate worktrees.
- **Owns** — the files or directories it may change. No two threads own the
  same file.
- **Prompt** — the first message: goal, constraints, what "done" means, how to
  validate, and what to report.
- **Outputs** — the commits, files, milestones, or report the thread must
  produce, specific enough to check.
- **Order** — which threads run in parallel and which wait for others.

Keep revising the plan as the user gives feedback. Do not spawn implementation
threads until the user clicks Build or clearly asks to begin implementation.

## Running a warp

1. Put yourself in the warp (`create`, then `assign`), unless you already are.
2. For a thread that needs its own worktree, create one from your current HEAD
   so it builds on your branch, not the default branch:
   `git worktree add -b <branch> <path> HEAD`. Pass the path as `cwd`.
3. `spawn` each thread in the current stage.
4. `wait` on all of them and end your turn.
5. Read delivered results. Check the outputs against the plan (`read_thread`,
   `git log`, the files). Send corrections with `kind: request` and wait again,
   or accept each child's result with `finish`.
6. Merge each thread's branch into yours when its work checks out, then start
   the next stage.
7. Record one milestone per deliverable in your own record, citing the threads'
   commits.
