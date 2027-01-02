# Agents working together

River Pilot is built for many threads at once. A warp groups the threads of one
effort; a thread can spawn workers, delegate a plan, ask a reviewer for a
verdict, watch other threads settle, and stay persistent so it keeps watch
while you are away. This page covers those tools, and how River Pilot keeps a thread
from stopping with its work unfinished.

## Warps

A warp is a named group of threads for one workstream or effort — not a git
repository or workspace. Folders and git worktrees belong to each thread, so
one warp can group threads across different repositories or linked hosts.

| Concept | Role |
| :-- | :-- |
| **Thread** | One agent conversation with its own model, working folder (or git worktree), instructions, scratchpad, plans and pull requests. |
| **Folder / git repo** | Lives on each thread ([Folders and worktrees](workspaces.md)), not on a warp. Change it per thread with **Change workspace…**. |
| **Warp** | A named, colored sidebar group for one effort or team of threads. Scopes agent coordination (`warp`, `watch`, [warp-scoped memory](memory.md#scopes) and warp standing orders) and can span multiple repositories or hosts. |

You can create and manage warps directly in the desktop app:

- **Create a warp:** right-click any top-level thread that is not already in a
  warp and choose **Create warp…** to set its name and color.
- **Add or move threads:** drag top-level threads into or out of a warp in the
  sidebar, or click **`+`** on the warp header to start a new thread inside it
  (a new thread started in a warp defaults to a sibling thread's working folder
  on that host).
- **Collapse, reorder, edit or dissolve:** click the warp header's caret or
  name to collapse it, drag the header to reorder warps, or right-click the
  header for **Edit warp…** (name and color) or **Dissolve**. Dissolving a warp
  removes only the group, never its threads, files or worktrees.

Ask an agent to split work across threads and it uses the `warp` tool:

- `spawn` starts a thread in the warp with a work request. By default it is a
  delegated child of the thread that spawned it, which accepts its result
  with `finish`; `relationship: "top_level"` makes an independent sibling.
  A child shares its parent's worktree unless it is given a folder of its
  own. A thread that exists because of another thread's work is that
  thread's child; a top-level thread is for work you asked for as its own
  topic and for standing threads, such as monitors and captains.
- `send` messages any thread. `kind: "request"` starts work and returns the
  reply that ends the recipient's turn; `message`, `blocker` and `progress`
  are events the recipient reads at its next model call.
- `wait` sleeps until named threads settle or need you; `list`, `create`,
  `assign`, `set_orders` and `dissolve` manage warps and their standing
  orders.

A thread names another in any message as `[@Title](thread:<id>)`, which shows
as a chip that opens it. A request from another thread never carries your
permission to commit, merge or do anything else reserved for you, unless you
marked that thread [Acts for me](#threads-that-act-for-you). The built-in
`/river-pilot-warps` skill teaches agents the whole tool, and `/warp-captain` runs a
persistent coordinator for one warp ([Chief of Staff](chief-of-staff.md)).

## Persistent threads

**Persist** in a thread's context menu, `/persist` in a message, or the
`persist` tool makes a thread persistent: it never idles. Events are the hot
path — a user message, an answer, or a peer event starts a turn at once. The
tick is the safety net: when the thread goes idle, waits on its child threads,
or waits on running tools, it arms a deadline
(`persistent.tickSecs`, 60 minutes by default), an event wake clears it, and
if nothing woke the thread for the whole interval, plus a fixed delay of up to
10 minutes taken from a hash of the host and thread ids, River Pilot starts a turn
with a tick prompt. Consecutive zero-tool, silent safety-net ticks
(`persistent.quietTicks`) double the interval up to the backoff cap
(`persistent.tickBackoffMaxMinutes`, else `tickBackoffMaxMinutes` in
`ticks.toml`, 480 minutes by default; 0 turns backoff off), never below
`persistent.tickSecs`. Any human message, peer event, watch digest, dated
reminder, or answered question wakes the thread immediately and resets the
interval; a tick that calls a tool or replies also resets it to
`persistent.tickSecs`. A tick that comes while a turn waits on running tools
joins that turn rather than starting another, and any work in the turn
restarts the interval. A delegating or tool-waiting thread keeps its
deadline in `persistent.busyTick`, so it never shows as sleeping.
Open child threads, open requests, and Needs-you questions do not hold a tick
back.
`sleep_thread` still works and takes precedence; its reminder arrives as a
request that starts a turn instead of a sidebar alert.

A transient failed turn re-arms with backoff (1, 2, 4… minutes, capped at the
interval), plus the same kind of fixed delay, up to the backoff. Terminal quota
exhaustion (`429` or streamed quota errors) cools down until the provider's
`reset_at` (or `retry_after_seconds`, capped at 7 days, defaulting to an 8-hour
floor when absent; `persistent.retryAfter`) instead of retrying every minute,
and clears immediately if you switch models or resume. The count behind the
backoff (`persistent.failures`) is of turns that ended failed, disconnected or
killed since a turn last ended idle, and resets whenever one does;
`persistent.lastFailure` (its time and reason) keeps the latest such turn
after the count resets, so `read_thread` shows why the thread last failed.
Stop pauses persistence until the next human message or Resume. Retiring the
thread clears it.

Moving a persistent thread to Backlog or Retired in the window (the buttons on
its row, its context menu, the menu bar's Thread menu, or the workspace menu)
asks first, in a small confirmation beside the control that asked: to its
right, or below it near the window's edge. A menu's choice points at the row
the menu was opened on, and the menu bar's at the thread's row in the list,
or opens in the middle of the window when that row is not in view. The
confirmation says what the move does. Retired turns persistence off, and
**Restore** does not turn it back on. Backlog leaves it persisting: it still
ticks and wakes on messages, and only its row leaves Active. **Mark finished**
on a persistent subthread asks too: it retires the thread, which stops its
tick, but keeps its persistence setting. Moving a thread to Backlog or Retired
moves every thread under it as well, so it also asks when one of those
persists, and names them. **Cancel**, Escape, or a click outside changes
nothing. A retired thread does not tick, so moving one never asks. A move an
agent makes (`warp` `act set_placement`, `ui set_placement`) goes through the
host and never asks.

Persistence survives a restart. Every other thread that was mid-turn resumes
on its own, as
[Stop All Threads and automatic resume](using-river-pilot.md#stop-all-threads-and-automatic-resume)
describes, unless you stopped it; a thread that was idle stays idle and a
peer event still wakes it. A thread an earlier build left waiting on a
question comes back idle, its queue as it was, with the question still open;
one also waiting on an approval was mid-turn and resumes.
A persistent thread's queue stays as it was, so a thread you stopped stays
paused and the rest keep running. A paused thread's sidebar subtitle reads
"paused · N waiting" while peer events sit undelivered, and the `state` tool
reports `queuePaused` and `inboxPending` so a thread that acts for you sees
both in one query. On launch River Pilot
delivers the requests and peer events that reached a persistent thread before
the restart, and starts every unpaused persistent thread's turn with one
restart notice. It reports what River Pilot already did — when it restarted, how
long it was down, whose interrupted requests it resumed, which stopped, held,
or paused threads stay as they were, and that paused persistent threads stay
paused — and asks for nothing. A persistent thread that was itself mid-turn
gets that notice in place of the generic recovery prompt. Restarts within ten
minutes of a thread's last notice send it no new one; an unread notice is
replaced, and a thread that was mid-turn always gets one so its turn resumes. A caller whose requests the restart interrupted gets
one coalesced failure event listing them instead of one per request. Idle on
a persistent thread never alerts or marks the thread unread; `notify_user`
still does. The sidebar shows an armed thread as a gray dashed ring, and a
paused one as a gray square.

## Open tasks and nudges

A thread that ends its turn with "Waiting." while its work is unfinished
would otherwise sit idle until someone read the transcript. Instead it carries
an open task, and a non-persistent thread with one gets nudged back to work.

A turn that ends idle is the final reply; River Pilot does not read the text.
What it reads is what the thread still has in flight at that moment, after
the structural waits are ruled out: a running tool (`watch_pr`, `warp wait`,
`bash`) keeps the thread working, an open `ask_question` decision keeps
thread-caller requests open until it is answered or ignored, children
and outgoing requests make it delegating, and a `sleep_thread` deadline is
an explicit wait that keeps thread-caller requests open until the reminder
resumes the thread. A thread that goes idle past all of those has an **open
task** when either holds:

- it drives an attached PR (its own, or one it attached `via` its parent)
  whose last recorded state is open and not a draft, with checks pending
  or failed (a cancelled check is neither);
- one of its active plans has a task `in_progress`;
- its local worktree has a merge in progress (`MERGE_HEAD` in its Git
  directory): "worktree <path> has an unfinished merge". River Pilot runs no git
  for it. A child sharing its non-retired parent's workspace leaves that
  signal with the parent; the child's own PRs and plans still count.

The open task is one line, `nudge.task` on the thread, the sidebar's orange
dashed ring ("Idle with open task · PR #41: checks pending"), and
`openTask` in the `state` tool. It names the active requests from thread
callers first (`request from <caller> (<id>): <first 200 chars>`), then the
PR or plan task.

While the task is open, requests from thread callers stay active instead of
completing with the "Waiting." text: the caller stays `delegating` and sees
`openTask`. Human-addressed requests complete with the reply; the person who asked sees
it and decides. A thread that goes idle with an open task
arms a one-shot nudge (`nudge.afterMinutes` in `config.toml`, 10 by default,
0 disables nudging and the hold with it). Any wake clears the armed nudge;
the next idle with an open task re-arms it. When it fires, River Pilot queues a
scheduled prompt that starts a turn:

> You went idle with an open task: request from Chief of Staff (2b49…):
> River Pilot fix: … / PR #41: checks pending. Either finish it, wait on it
> explicitly (watch_pr, warp wait, sleep_thread, ask_question), or reply to
> the caller saying what blocks you. Do not end a turn with the task open.

A request gets three nudges. If the thread idles with the task still open
after the third, each thread caller with an active request gets a
`kind: blocker` peer event ("<thread> (<id>) idle with open task after 3
nudges: …"), the held requests complete with the thread's last reply, and
nudging stops until a new request starts, which resets the count. A thread
whose PR record changes while it is idle (another thread's `watch_pr`, the
PRs pane) re-reads its open task: when nothing is open any more, its held
requests complete at once. Persistent threads are never nudged or held;
their tick covers them.

A parent can accept an idle child's completed last assistant reply with
`warp finish`, even when an open-task signal held its request active. River Pilot
settles the request, delivers the result once, clears the nudge, and retires
the child. The reply must follow the latest active request. Running turns
or tools, queued requests, unread peer events, unanswered questions, and
unfinished delegated work still block acceptance. Repeating `warp finish`
on a finished child leaves it unchanged.

### Waiting for someone else

An open task is work River Pilot brings the thread back to. A thread can also
have work left that only someone else can move, such as a pull request with
passed checks that waits for another thread's go. Nothing is wrong and nothing
should wake it, but it is not finished either. Its icon is then a gray dashed
ring instead of the gray circle, and the tooltip says what it waits for. This
is `waitingFor` on the thread:

- `thread`: another thread it named ("Waiting on Release captain");
- `text`: anyone or anything else, in its own words ("Waiting for the signed
  contract");
- `prs`: the open pull requests it drives, whatever their checks say ("Waiting
  to merge PR #41"). A pull request a subthread attached counts for
  its parent too.

The first of these that is set is shown. A thread says the first two with the
`ui` tool's `set_waiting` before it ends its turn. River Pilot can't work this
out by itself: a turn that ends idle completes the user's request, and an
interim answer ("wait, you are next") completes another thread's request the
same way a final one does. It never guesses from the text.

A wait ends by itself. One for a thread ends when that thread sends anything
but a progress note or a `watch` digest, and shortly after it retires for good
or is deleted. One in words ends with the thread's next turn. Both end with a
new request. A pull request ends it by merging or closing, which River Pilot
sees within about a minute.

A linked computer that may not see some thread here, such as a private one on a
computer without private threads, is told only that a thread waits: its icon is
the same and the tooltip says "Waiting". That holds for every thread here, and
still after the hidden one is deleted.

**Parked work stays quiet.** A draft pull request does not count: marking it a
draft says it isn't ready to merge, and nothing will happen to it by itself.
Neither does anything on a thread with a hold, which also ends a wait it named.

No tool's answer carries `waitingFor`, whichever computer the tool runs on: an answer stands in the calling thread's
transcript, which someone who may not see the thread it names can read. The
`state` tool says `waiting: true` and not for what.

`waitingFor` is only shown. It never nudges or wakes a thread, never holds a
request open, and never decides whether a reminder resumes one; only the open
task does those. When a thread has both, the open task is drawn. An undismissed
alert's orange diamond comes before either.

### Sleeping and reminders

A `sleep_thread` deadline is an explicit wait, so sleeping is never nudged
and a thread caller's request stays open across the sleep. At the deadline
the reminder resumes the thread only if it has an open task: a thread
caller's request, a ready PR with checks pending or failed, an in-progress
plan task, or an unfinished merge. Then River Pilot queues `Reminder: <text>` as a
scheduled request that starts a turn, the same path a persistent thread's
reminder takes. A pure reminder ("remind me tomorrow" on a human-only thread)
does not: it posts the reminder as a card and marks the thread unread. On a
persistent thread `sleep_thread` is a reminder rather than a sleep: it
succeeds with delegated children, queued work, and peer events outstanding,
the tick keeps running alongside it, and at the deadline the reminder arrives
as a scheduled request even while the thread delegates, or joins the turn
while that turn waits on running tools. The
`state` tool reports `sleep: { until, reminder, resumes }` per sleeping
thread and `reminder: { until, text }` per persistent thread holding one, so
a thread that acts for you can see whether a sleeping worker will
wake on its own. **Wake now** on an idle thread with an open task delivers
the reminder at once; on a pure reminder it cancels the sleep.

## Briefs

A brief is a Markdown document an agent writes for the user to keep and
reread: a research write-up, a decision record, one report of a recurring
series. Agents write one with `create_brief`, revise it with `update_brief`,
and read or list them with `read_brief`. A brief is an artifact of kind
`brief` in the store that holds plans, so it has revisions, an owning thread,
and cross-host reads like a plan, but no tasks, approval or Build.

The **Briefs** view lists every brief in a sortable table, and the plan list
leaves them out. A `brief:<id>` link in a message shows as a chip that opens
the brief, as `plan:<id>` does for a plan.

**Download** in a brief's toolbar, its row in the list, or its right-click menu
saves it as a PDF, or as the Markdown or HTML it was written in. The PDF holds
the brief's images and works without River Pilot. Links to web pages and within
the brief still work; links to local files and threads become plain text. A
note stands in for an image that can't be read, for a video, and for an image
on the web, which River Pilot never loads. Location and camera details are
removed from photos.

## Delegating plans

The `delegate` tool moves an existing plan to a new thread and starts its agent
with a supplied task. It defaults to `relationship: "top_level"`; use `"child"`
for a child whose result the source thread accepts with `warp.finish`. Both
return their result to the calling thread. No warp setup is needed.

The new owner inherits the source workspace and model, not its conversation or
saved permissions. The plan keeps its ID, tasks, and revision history. Source
threads retain links under **Delegated plans**, and the plan links back to its
previous owners. Only the current owner can update or build it. Delegation does
not authorize implementation of an unapproved plan.

## Watching threads

The `watch` tool subscribes a thread to settled-state digests of other threads
without polling: `scope: "thread"` with a thread ID, `scope: "warp"` with a warp
id or name (its own warp by default), or `scope: "all"`. A thread never watches
itself, and a retired thread's subscriptions are dropped.

A digest is a peer event of kind `watch` naming the watched thread's title, id,
warp, what it did, and a short excerpt of its latest reply, question, or error.
It fires when the watched thread replies and goes idle, waits for a question or
approval, fails, disconnects, is killed, starts delegating, retires, calls
`notify_user`, or has an attached PR merge or close. Running never fires. A
turn that ends idle fires `replied` when the thread has replied since it last
settled idle or delegating, so a reply written before a message was steered
into the turn, or one a failure cut off, still reaches the watchers, and a
silent turn repeats nothing. A thread that was delegating and still is fires
again only when it has replied or asked a question since.

A turn that ends idle while a thread caller's request is still active, with no
running tool, queued message, unread peer event, sleep, reminder, or open
question, fires `stalled` instead of `replied`. It goes to the watchers and to
every thread caller of an active request, watching or not, once per turn end.
River Pilot
keeps one pending digest per watched thread and replaces it with the latest, the
way `kind=progress` events coalesce, then wakes the subscriber.

Two digests report arrivals rather than settled states. `scope: "all"` also
fires `created` when a new top-level thread appears — from the New Thread
button, `warp.spawn`, `delegate`, or a fork — with its title, id, folder, and
its first user message as the excerpt when it has one. `scope: "warp"` also
fires `joined` when a thread is assigned into the watched warp, including a
thread created there. The thread that caused the creation or the move never
gets its own digest, so a thread that spawns a worker hears about it only
through the worker's settled states.

`warp list` returns every warp with its threads and, under `unwarped`, every
live top-level thread that is in no warp, in the same per-thread shape. Every
tool argument that takes a warp (`warp assign`, `dissolve`, `spawn`, `watch`,
`state`, `style_warp`) accepts the warp's id or its name, matched exactly first
and then ignoring case; an ambiguous name is an error that lists the candidates
with their ids. `warp create`, and `spawn` with `new_warp`, refuse a name
another warp already has, in any case, and name that warp's id. A thread
that keeps a list of known threads in its scratchpad can diff `unwarped` on each
wake to find threads you started by hand, without watching everything.

`warp.spawn` takes `relationship: "top_level"` for an independent sibling in the
warp instead of a delegated child (the request's result still returns to the
caller), `persistent: {tick_minutes}` for long-lived threads, and
`role: "reviewer"`, which is recorded as `Role: reviewer` at the top of the new
thread's first message and makes the thread a one-shot reviewer.

`warp send` with `kind: "request"` is a steer. The request joins the
recipient's next model call ahead of its queued work, the same path as a human
**Steer**, even while another request is active or the recipient is
delegating. It keeps its own request id, and its final reply or failure
returns to the sending thread. A request steered into a running turn completes
with the others active on that thread when the thread goes idle, as a human
steer does.

A thread with an open question takes requests and events (`kind: "message"`,
`"blocker"`, `"progress"`) as any other: `ask_question` never pauses it. While
a question it waits on is open, its requests stay open when a turn ends, so a
sender reads the question, not a result (`request_status`, `river-pilot thread
wait`), until the question is answered or dismissed.

## Reviewer threads

A `role: "reviewer"` thread is a one-shot: its report is the deliverable. Spawn
it as a child of the thread whose work it reviews. Its report is the child's
result, so no `warp finish` is owed: when its request completes and the report
has been delivered to its parent, River Pilot accepts that result and retires
the reviewer in the same step. A top-level reviewer nests under the thread that
spawned it while it runs, and retires the same way once its report reaches the
caller's inbox. Either way its history and worktree stay intact and the sidebar
never shows an idle reviewer beside the real work: a child reviewer moves to its
parent's finished subthreads, and a top-level one to Retired. A later `warp send { kind: "request" }` to the
same reviewer (a re-review after changes) moves it back to Active for that
request, and it retires again when it reports. A report addressed to you rather
than to a thread, or one that could not be delivered because its caller is
gone, leaves the reviewer in place so the report is not lost; a child reviewer
that reports to another thread than its parent waits for its parent's
`warp finish`. The `state` tool
shows `role: "reviewer"` and `author` on such threads.

A `/name` written in a request another thread sends loads that skill in the
recipient, resolved against the recipient's own skill list the way the composer
resolves it; unknown names are ignored.

### The reviewer model

`[review] model` is the reviewer for `/ship` and for any `warp.spawn` with
`role: "reviewer"` and no `model`. It defaults to `gpt-6-astra`. Such a spawn
with no `effort` runs at `effort` from `review-effort.toml` beside `config.toml`,
or, when that is `""` or absent (the default), at the effort of the thread that
spawns it. Either way, a level the reviewer model does not take becomes `high`.
**Settings → Agent → Model** sets both (**Reviewer model** and
**Reviewer reasoning effort**); by hand:

```toml
# config.toml
[review]
model = "fable"

# review-effort.toml
effort = "high"
```

The effort lives in its own file because `[review]` rejects unknown keys: an
older build reading it after a rollback would fail the whole config load.

The model value is a listed model ID or nickname. A spawn fails when no listed
model matches it. An old `[review] pairs` key is rejected, which fails the whole config load;
replace it with `model`.

## Threads that act for you

A thread's context menu has **Acts for me**. Only you can set it, and the
sidebar row shows **Acts for you** while it holds. Requests, peer events, and
question answers from that thread are tagged `delegate` and shown as
"From <title> (acts for you)" in transcripts and in the text other agents read.
Their host guidance says that such a request or answer carries your
authorization within the standing order it quotes, and that every other thread's
request carries none. **Stops acting for me** clears it.

While it holds, the thread is pinned. The host refuses to retire, backlog,
fork or delegate it, move it out of its warp, or dissolve that warp, from any
window, phone, CLI, or thread, itself included; the error names the thread and
says to remove its acts-for-me privilege first. Its row hides **Move to Backlog** and can't be
dragged; **Retire** and **Fork thread…** are disabled. It can still join a warp
when it has none, return to Active, reorder within its warp, be renamed,
paused or stopped, and change its instructions. Only an active, independent
thread gets the privilege, and getting it cancels a retirement the thread had
asked for. **Stops acting for me** unpins it at once. A dissolution that
arrives from a linked host still ungroups a pinned thread, because a dissolved
warp ends on every host; the thread stays in Active.

Such a thread also gets the read-only `state` tool: what you see in the
sidebar, as data. It returns every non-retired thread (children included, with
`parent`) with its warp, placement, status, `activeTurn`, `unread`, `role`
(`reviewer`, with its `author`), branch and head, pending question or approval, queued and running-tool counts, attached
PRs, and last message excerpt; every warp with counts by status; the unwarped
top-level threads; and the alert counts the bell shows. `filter` narrows by
warp (id or name), placement, status, unread, or `needsHuman`. Other threads do
not see the tool.

Such a thread can also put a thread with no parent under another thread in the
same warp and sidebar section, with `warp act` and `set_parent`. The moved
thread keeps its conversation, folder, requests, questions, Needs-you cards,
persistence and reminders, and its pull requests go with it, held by its new
top-level ancestor as a child's are. Work it finished before the move is not a
result its new parent must accept, and nobody is told or woken. A thread in the
middle of a turn for a request reports that request as before; the result after
it is its parent's to accept. `make_independent` puts it back as it was, pull
requests included. The moved thread, the threads under it, the new parent and
the threads above it must all run on the same computer; the moved threads must
already have the settings the new parent gives the threads under it (keeping
them on this computer, say); none of the threads above may be shared with
teammates; and a pull request it holds for a thread no longer under it must be
detached first. Another computer on an older River Pilot refuses the move and names
the update to install.

## Pull requests

`attach_pr` from a delegated child records the PR on the child's top-level
ancestor, with the child as `via`, so the PR stays on a row you can open after
the child collapses in the sidebar or retires. The ancestor's **PRs** tab lists
it as "via <child title>", the sidebar badge and merge or close digests belong
to the ancestor, and `pr_status`, `watch_pr`, `merge_pr`, and `detach_pr`
without a URL resolve to it from the ancestor or from any thread beneath it. A
published thread's conversations keep their own PRs. Opening the store re-owns
PRs that earlier children attached. `merge_pr` runs `gh pr merge --delete-branch`;
on a repository with a merge queue, where GitHub rejects that flag, it runs
again without it and reports `outcome: "queued"` instead of `"merged"`, since
the queue merges the PR and deletes the branch later. `gh pr merge` joins a
merge queue through GitHub's auto-merge: when the repository has auto-merge
turned off and GitHub refuses it for that, `merge_pr` adds the PR to the queue
directly with the `enqueuePullRequest` mutation, at the head it read. When that
returns anything but the queue entry, `merge_pr` reads the PR back once
(`mergeQueueEntry` and `mergeStateStatus`), since GitHub may have queued it
before the error: in the queue, it reports `queued`; outside it, it fails with
GitHub's merge state and what the failed call printed; when the read fails
too, it says the PR may or may not be queued, to check it first. A PR closed
or removed from the queue by the time `merge_pr` reads it again is an error,
not `queued`.

A peer event that names PRs carries River Pilot's status block for up to five
of them, read from GitHub (`core/src/pr_report.rs`). Each line names the PR as
`owner/repo#N`. The references resolve as links do in the sender's chat
([Using River Pilot](using-river-pilot.md#message-formatting)). A URL and
`owner/repo#N` name their repository. `name#N` names the one repository of that
name that the sender knows (its workspace's, those of its PRs, one the message
names) or that GitHub lists for their owners. Before it reports, River Pilot
reads an owner's list it holds no fresh copy of, for at most two seconds; an
owner whose read failed or did not finish waits five minutes before the next.
Until a list is read, a word before a number may be a repository's name, so
`PR #N` gets no line either.
A bare `#N` names the sender's own PR with that number, including one a delegated
child attached, which its top-level ancestor holds, whatever the child's parent
is now. With none, it names the workspace's PR, unless the message names another
repository. A thread another host runs has its PRs there, so its bare numbers
and short `name#N` references get no line. The ordinary `details` reply carries a thread's PRs for its chat
(`referencePrs`): every PR it attached, or `null` when this daemon answers from
its replica of another host's thread. Only prose counts,
read with a CommonMark parser as the chat's Markdown reads it: references and
names in code (fenced, indented, or inline, in any quotation or list item),
HTML, math, images, a link's words, or a link's target off GitHub are read as
neither, nor is an escaped `\#N`. A heading names repositories but holds no
reference. A
reference that does not resolve to exactly one repository gets no line, rather
than another repository's status.

Every reader in the daemon shares one poll per PR (`core/src/pr_poller.rs`):
`watch_pr`, `pr_status`, `pr_check_log`, `merge_pr`, `attach_pr`, the **PRs**
tab refresh, chat PR link previews, and peer-event PR status lines subscribe
to it, so any number of watchers on a PR cost one poll. One ticker polls every
watched PR: each tick reads the due PRs together in one aliased GraphQL query
per six PRs (`fetch_batch` in `core/src/pr.rs`), which also returns the
`rateLimit` it cost. A PR with more review threads, comments, or checks than the first page
holds reads its other pages alone.

A PR is polled every `RIVER_PILOT_PR_POLL_SECS` (20) while it changes, doubling up
to eight times that while it does not; PRs due within a quarter interval join
the same tick. `pr_status`, `pr_check_log`, and `attach_pr` can reuse a poll
from the last five seconds. Automatic PR refreshes can reuse one from the
last thirty seconds, or five while GitHub computes mergeability. A manual
**Refresh** asks the poller for a new read instead of reusing a cached result.
When GitHub reports under a fifth of the hourly GraphQL points left, polling
stops until the window resets, and one-shot readers get the latest snapshot
with a note saying how old it is. A failed poll never ends
a `watch_pr`: the poller retries with backoff (until the window resets after a
rate-limit error), records the error on the PR, and the result carries
`lastPollError`.

Every PR read also fetches GitHub's merge-queue state (`mergeQueueEntry` and
the latest merge-queue timeline event).
The PR record's `mergeQueue` is `{state: "queued", position, entryState,
enqueuedAt}` while the PR waits in the queue, and `{state: "ejected", reason,
at}` when the queue removed the open PR without merging it. A queued PR does
not await you: `pr_status` and `watch_pr` say `queued to merge (position N)`
instead of its mergeability, peer-event PR status lines say `in merge queue`,
and its **Needs you** item reads `queued`. An ejected PR's item returns
undismissed with the queue's reason, even if it was dismissed earlier. `watch_pr` reports
entering or leaving the queue as `mergeable_changed`; leaving it without
merging also reports `closed`, so a watcher waiting for the merge wakes.

When required checks or reviews are still pending (`mergeStateStatus`
`BLOCKED` or `BEHIND`), `merge_pr` runs `gh pr merge --auto` instead and
reports `outcome: "armed"`. GitHub then merges the PR, or adds it to the
merge queue, once its own rules pass; later pushes keep it armed. A
repository with auto-merge turned off refuses that: `merge_pr` then adds a PR
whose branch has a merge queue to it directly, as above, and otherwise fails
with what the PR still waits on (the required checks still running, a
review, a conflict) and says to call it again once the PR is ready. `merge_pr`
refuses a draft or a PR with a failed required check, and reports an already
queued or armed PR without changing it. The PR record's `autoMerge` is
`{enabledAt, enabledBy, mergeMethod}` while armed; `pr_status` says
`Auto-merge armed` or `Auto-merge not armed`, peer-event status lines say
`auto-merge armed`, and an armed PR's **Needs you** item reads `armed`
instead of `merge`. One that still needs your approval reads `approve`.

Required checks are the contexts the base branch's rulesets
(`GET /repos/{repo}/rules/branches/{base}`) and branch protection
(`GET /repos/{repo}/branches/{base}`) require, cached for five minutes per
repository and branch. Each check in `checkDetails` carries `required`, and a
required check that has not reported yet is listed as expected.
`watch_pr`'s `required_checks_settled` fires once every required check has
finished, ignoring advisory checks; with none required, every check counts.
On private repositories whose GitHub plan does not include branch rulesets
(such as GitHub Free), GitHub's plan-gated HTTP 403 from the rulesets endpoint
counts as known empty rulesets; any other error reading rulesets or branch
protection (missing rights, SAML, rate limit, 404) still returns the PR with
a note that required checks are unknown and keeps `merge_pr` from treating
them as passed.

`watch_pr`'s `conflict` fires while the open PR conflicts with its base
(`mergeable` `CONFLICTING` or `mergeStateStatus` `DIRTY`), and `pr_status` and
`watch_pr` summaries say so. A PR that turns conflicting between two polls of
a watch is reported as `conflict` even when `until` omits it, including a
conflict that returns after a resolution: a conflict blocks the merge and can
stop `pull_request` checks from running, so a watcher waiting on checks, the
merge, or auto-merge would otherwise sleep until its timeout.

A bot that edits one sticky comment in place wakes `new_comments` on every
edit; `review_changed` fires on a submitted review or a changed review
decision.
