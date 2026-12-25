# Notifications, Needs you and the Status board

River Pilot tells you when an agent finishes or needs you, and keeps one list of
everything that waits on you, across every thread and host. This page covers
alerts, the Needs you list and the Status board, and the Analytics view.

## Agent notifications

River Pilot alerts when human-requested work reaches idle with an unread final reply.
Progress messages and replies while tools or delegated work remain active stay
quiet. A reply already read or covered by `notify_user` does not alert again.

The agent can also use `notify_user({message})` to publish one message and request
an alert before idle, such as a PR ready while `watch_pr` keeps running. The tool
does not end the request or stop background work. Agents use it sparingly for
intermediate milestones and follow your requested notification frequency. A
notification is already a delivered message; agents do not repeat it in a final
reply. A later new final reply can alert when the remaining work finishes.

When you ask something while an agent works, including while it waits for
running calls, the agent answers with `notify_user` as soon as it knows the
answer and then continues, even while it keeps doing work the same message
asked for. Only a final answer that leaves nothing running answers without
it, and a request for work alone gets no notification.

The first `notify_user` after a message you sent into the turn a thread was
working on, a turn peer events woke included, is marked as that message's
answer (`answers` on the item; `Store::address_answer`). Whether a message
joins that turn is recorded when you send it (`Store::mark_joined`); one sent
with **Send after turn**, or one that reaches the agent only after the turn
ended, starts its own turn and gets the final reply instead. The answer shows
as an **Answer** card, set apart from the agent's progress messages. When
other messages separate the two, the card quotes your message and your
message shows **Answered · time**; each jumps to the other and moves focus
there, loading older messages when the question is not loaded. A
notification about the task the thread started with, a later notification,
and one after a request River Pilot sent itself stay ordinary messages. Nothing
guesses which messages are questions: a message the agent did not answer with
`notify_user` keeps its ordinary look.

On a Mac, clicking an alert opens what it is about in the copy of River Pilot that
posted it, launching that copy if it is closed. This holds when several renamed
copies run side by side; each of them needs a build that records which copy
posted an alert, or a click may open another copy. A copy started on a profile
of its own (`RIVER_PILOT_HOME` and the like) gets its clicks only while it runs.
Two windows of one app on different profiles are not told apart: either may get
the other's clicks.

**When an agent finishes or sends a notification** controls both kinds of alerts.
Input requests and failures keep their separate settings. Nothing alerts, on the
desktop or a phone, for the thread you are looking at: the selected thread
(the focused pane in a split view) while the River Pilot window is focused. You
already see its replies, notifications, questions and failures land, and its
messages stay read. This holds for threads on this machine and on every host
in its `hosts.toml`: the window's daemon tells each host it dials when the
window gains or loses focus, and which of that host's threads it shows.

`notify_user` speaks for the user's own threads only. When the active request
came from another thread, or the thread reports to one through
`warp({op: "report", thread})`, the message and its needs go to that thread as
a `message` peer event, and nothing alerts the user or reaches **Needs you**.
That thread decides what to raise. A thread marked **Acts for me** always
notifies the user, including from a turn that only peer events woke. Direct conversation is unchanged: a final reply to a human
request still goes to the human, and so does a `notify_user` while the request
the thread works on is a message you typed in it, even when the thread reports
to another; River Pilot's own requests to it (ticks, reminders, nudges, a Build,
a recovery) still report there. Restart recovery preserves unread state instead of marking every
interrupted thread unread.

Showing a thread in a focused window clears its unread dot on the same frame;
the host learns of it on the control connection. The window keeps the thread read until the host's own read
arrives on the data connection, which carries thread updates in order, so a
host state from before the read never brings the dot back and news after it
always does.

The window's Dock badge is the Inbox count: the questions and approvals
waiting on you, across every host the window shows. Unread threads do not
count toward it.

The Inbox page lists what threads declared, questions and approvals first, and
shows the selected row beside the list. The selected row, the first one until you
pick another, stays selected while rows sort in above it. When it leaves the list,
or a filter hides it, the next row in the list as you last saw it takes its place,
else the one before it. A question or an approval is answered
there without opening its thread; any other row has its own controls and a
button that opens the thread. The up and down arrows move through the list,
Enter opens the thread, and a letter chooses that option of the selected
question.

Every thread holds its open decisions in its dock (see
[Decision dock](chief-of-staff.md#decision-dock)). **Settings → Appearance →
Window → Keep the latest report over the message box**, saved on each device,
shows the latest report or answer to you from the thread that acts for you
over the message box until you reply or close it; the message stays in the
transcript.

`notify_user` takes a `priority`. `fyi` puts the message in the transcript and
marks the thread unread without an alert. `normal`, the default, alerts as above.
`urgent` shows a macOS notification with a sound even with the finish setting
off, and sends the push with the `time-sensitive` interruption level
(`interruptionLevel` in the push payload). Like every alert, it stays quiet
for the thread you are looking at.

## Needs you

**Status board** lives in the workspace pane beside the chat, alongside Plans
and PRs. Click the **Needs you** count badge on the selected thread's sidebar
row (clicking it on another thread opens that thread) or choose **Status
board** in the workspace views. The `open_needs` keyboard binding opens the
board. Agents can use `ui({action: "open_document", document: "status"})`;
`document: "needs"` remains an alias.

Status board and Daily are tabs like any other: each thread keeps its own open
tabs, and switching threads restores the destination's selected tab or an empty
pane. A thread shows the board only after the board is opened there.

The workspace pane's tabs head the conversation: the strip starts with the
thread's own tab, named for the thread, which stays put, and choosing another
tab shows it where the chat was. **Show tabs in a sidebar**, in the title bar's
**···** menu, makes the pane a sidebar beside the chat instead, and **Show tabs
above the chat** puts it back. The button at the far end of the strip and
**Settings → Appearance → Layout** (**Tabs** or **Sidebar**) do the same,
saved on the device across restarts; it starts as Tabs. With the tabs above the
chat, the workspace pane's shortcut (`toggle_record`, ⌘⌥B by default, as from
the palette or **View → Toggle Record Pane**) makes them a sidebar beside the
chat and opens it, whether or not the thread had it open before: a tab that was
in front of the chat shows there, beside it. From then on the shortcut shows
and hides the sidebar. In a window with no room for a sidebar it goes between
the chat and the tab behind it instead. The first time the strip shows, a card
points at its **+**, and then one at the sidebar button.

As a sidebar, each thread remembers whether its pane is shown or hidden, and a
button in the title bar shows and hides it; hidden, the button counts the open
tabs. On a large screen (1,600 points wide or more: a 16-inch MacBook, not a
14-inch one) a new thread starts with the sidebar open. On a smaller screen, or
in a window with no room for the pane beside the chat, it starts closed and
stays out of the way until something opens in it. Switching threads restores
each thread's own choice: leaving a thread with its pane open, visiting a thread
with nothing open, and coming back restores the open pane, while hiding the pane
in a thread keeps it closed when you leave and return. The pane opens when a
document opens in the thread on screen: a tab, file, plan or brief you open, or
a document an agent opens there with `open_document` or `create_plan`. A
document an agent opens in a thread that is not on screen comes in front in that
thread's pane without changing whether the pane is open or closed, so an
off-screen update never reopens a pane you closed. In a split view the pane
follows the focused thread. Going to a thread never opens a thread list you
closed either.

The empty sidebar offers **Search files**, **Open file**, **New browser tab** and
each view, the same choices as the strip's **+**. Open tabs sit in a strip that
scrolls when it is full, each as wide as its name: drag a tab to move it, and
close it with middle-click or the × that comes over the end of its name under
the pointer. A tab grows into the strip as it opens and shrinks out as it
closes. **+**, after the last tab, opens the views and **New browser tab**. A
browser tab shows a web page beside the chat, with an address bar and back,
forward and reload. A page loads only `http` and `https`, keeps its cookies and
storage apart from River Pilot's, and cannot call into River Pilot. It is
refused the microphone and the camera, so a call or a recorder in a browser tab
does not work. While a menu or dialog
of the window lies over a page, the pane shows a still picture of it. A web
link you click opens in a browser tab unless you send web links to your
default browser in Settings ([Web links](settings.md#web-links)). Browser
tabs are on macOS only for now: the page is a native window laid over the pane,
which a Wayland session gives River Pilot no way to place. Views also open from
their shortcuts and the command palette.

The compact stats row shows **Open PRs**, **Green PRs**, **Waiting**, and
**Running**. Each count opens a list of its PRs or threads. PR rows open GitHub;
thread chips select their thread. Enter or Space opens a list, arrows move
through it, and Escape closes it. Core supplies the lists with the counts.
Waiting counts non-retired threads with a pending question or waiting status,
once per thread. Running includes delegating threads without a pending question.
Green means passed checks with no pending, blocking, or failed CI review and no
refresh error. `state.stats` retains the full global counts for agent tooling,
even when `state` filters its thread list.

The stats stay above **Needs you**. Drag the horizontal handle below Needs you to
resize it; its cards scroll within that height. Arrow keys resize the split,
Home and End select its limits, and double-click restores the default. The split
is saved locally across threads and app restarts.

**Live history** combines thread lifecycle, PR, milestone, question, failure
and git records: a commit the `commit` tool made, HEAD moving as seen after a
turn (a commit, checkout, pull or reset made in a shell), a worktree that is
ready, and a PR `merge_pr` queued or armed (the merge itself is its own row
once GitHub reports it). A resolved Needs-you row ends with why it resolved: merged,
closed, answered, by thread, or replaced. A recorded initiator appears as a thread chip; only an explicit human
action says **you**. Unknown actors and automatic PR observations have no actor
label. A thread's delayed retirement names its active request's thread caller,
or the retiring thread on a human request or peer-only turn. Only the verb is colored.
Thread chips show the first title clause, up to 32 characters, with the full title
in the tooltip.

Core folds creation and initial warp assignment into the spawn line before
pagination. Reviewer lifecycle rows are hidden; their recorded verdicts,
questions, failures, and PR events remain. Later warp moves remain visible.
Newest is at the bottom. Older pages load on their own whenever the top of the
list comes into view, so a pane taller than its first page fills itself and
scrolling up keeps going; the list renders a bounded window and keeps your place
while you read older activity. At the bottom, new events stay in view.

Actor chips open their threads. Object chips reveal the source question or
error, or show the originating work record. PR chips open GitHub, warp chips
filter the sidebar, and milestone chips open the milestone. Tab reaches each
chip; arrow keys move between history rows.

History derives from the existing journal and question/error items, not model
prose. PR-open entries record the first attached snapshot, not GitHub authorship.
Merge timestamps come from GitHub. Warp moves and all retirement paths append
journal entries in the same transaction as the thread change. Spawns into a warp
made before River Pilot recorded them do not appear. Plan-created workers use the existing child-side `plan_delegated`
journal record. Indexed timestamp-and-ID cursors avoid scanning transcript history.
The board reads through a separate read-only database connection and refreshes
from the app's existing change events. Each event includes its cursor so the
client can replace a refreshed range without retaining collapsed rows or dropping
older cached history. The journal itself remains append-only.

The **Needs you** section lists only what a thread declares, and never hides a
declared item. A thread declares one with `notify_user` `needs` (`pr_approval`
or `decision`) or with `ask_question`; pending questions and tool
approvals show too. Something only the user can do, such as signing in, is a
decision: a question the user answers once it is done. Attaching a PR
(`attach_pr`) does not put it on Needs you.
Groups run PR approvals, actions, questions and tool approvals, then decisions,
across all threads, with the selected thread's items highlighted. Within a group,
a question or tool approval that pauses its thread comes first, then cards by
priority, `p0` to `p3`, then cards without one. Cards of the same priority keep
the place they were first shown in, and a new one goes after them; a card whose
priority changes moves once, after the cards already at its new priority.
The Inbox, the decision dock and the system tray menu (Windows and Linux) order
cards the same way; among cards of the same priority, the dock lists them in
the order they were asked and the tray menu newest first. Each PR item
carries a chip for its GitHub state, from the PR's last observation: `merge`,
`approve`, `checks failed`, `changes requested`, `conflict`, `behind`,
`blocked`, `pending`, `queued`, `armed`, `draft`, `merged` or `closed`. Only the
checks that gate the merge count: the required ones, or all of them when the
base branch requires none, so an approved PR whose only failure is an advisory
check (`UNSTABLE`) reads `merge`, and so does one GitHub reports `BEHIND` when
its base branch merges through a merge queue, which brings it up to date
itself. `pending` covers checks still running, a PR not observed yet, and
`mergeable: UNKNOWN`, which GitHub reports until a read asks it to recompute
mergeability after the base branch moves. River Pilot reads such a PR again every
10 seconds for its first minute of UNKNOWN reads, then every minute. An
`action` card has a title, an optional `https://` or `thread:` link, its steps
(`body`, Markdown) and a `due` time. No tool posts one: a memory proposal is
one, and a store may hold cards threads posted while `board` and
`notify_user` took `kind=action`. It stays until the thread resolves it with
`resolve_need` or you dismiss it. Each PR shows
once, preferring an undismissed item, across this daemon and its peers.
Declaring the same item again reopens it. Items survive reloads, and today's
**Daily** view shows the same list. Each thread's sidebar badge counts only its
own pending decisions, questions, and tool approvals (matching its Decision
dock and approval panel), and collapsing a warp rolls its hidden rows' counts
onto its header; PR approvals, legacy decisions, and action cards stay on Needs
you only.
`state` exposes the list as `needsHuman` and `read_thread` returns the thread's
subset, both with `dismissed` on each item; the `needsHuman` thread filter
matches only undismissed items.

Each card opens with the warp and thread it is about, as the title bar names a
thread: the thread its `thread:<id>` link names or that owns its pull request,
when this window holds that thread, else the thread that declared it. The
thread is a thread chip that opens it; a thread outside every warp shows
without one. A card with steps (`body`) shows only
its headline; clicking anywhere on the headline, or Enter or Space on it, shows
or hides the steps, and each card remembers which. Its link, when it has one,
is a separate **Open** control beside the headline. A card without steps opens
what it points at: PR chips show `#<number> <title>` and open GitHub, questions
and tool approvals open their thread at the pending item, and decision titles
open their linked PR in the browser or their linked thread at its pending
question, otherwise its latest reply or notification. The declaring thread's
chip opens that thread at the decision's row in the notification; it is the
card's first line, or a **Declared by** line when the card is about another
thread. A declaring thread this window does not hold shows as its title alone.
Each need in one notification has its own row. **Done** dismisses the decision without
answering a question, approving a tool, or merging a PR. Questions and approvals
disappear when answered; a PR item resolves when its PR merges or closes.

Every chip has a **×** button labeled **Dismiss: <title>**. Escape on a focused
chip also dismisses it. **Dismissed**, with its count at the right, sits at the
bottom of the section, starts collapsed, and lists dismissed items with
**Restore**. Dismissing a question or approval only hides its chip; the thread
still waits for an answer or approval.
A new question or approval ID appears as a new need. A dismissal lasts until
the thread declares the item again or the merge queue ejects its PR. A merged or
closed PR leaves both lists.

Agents post with the `board` tool (`add` a `merge` or `decision`;
`update`, `resolve`, `list`). It writes the same `human_decisions` rows as
`notify_user` needs, without a message, so the rules below apply to both.

Agents register decisions with `notify_user({message, needs: [{kind: "decision",
title, url}]})`. These needs persist separately from the notification text; prose
alone does not create a chip. `url` is a `thread:<id>` link or a full GitHub PR
URL. A `thread:<id>` link names the thread the item is about, which need not be
the declaring one; `ask_question` names it with `about`. A `pr_approval` need resolves when its PR merges or closes, regardless of
approval verification. A `decision` need stays open when its linked PR merges or
closes; only an answer, **Dismiss**, `resolve_need`, or a replacing declaration
resolves it. River Pilot polls a decision's PR each minute until it merges or closes,
to keep its chip current. A merge-queue ejection also
restores a dismissed declared `pr_approval` card. PR refresh publishes the removal;
the local 30-second sweep also publishes the current list. Startup resolves
stale needs from cached PR observations. Each resolution adds a `resolved` event
to the Status board history. Resolved needs leave `state.needsHuman` and
`read_thread.needsHuman`; `read_thread.humanDecisions` retains them with
`resolved: true`.

A thread-linked decision persists until **Done** or **Dismiss**. Its identity is
the declaring kind, thread, URL, and title. Distinct titles on one URL stay
separate, and dismissing one leaves the others alone. Repeating the same
declaration does not duplicate it; for a `pr_approval` or `action` it reopens a
resolved or dismissed item. A decision has no expiry, and the
completion of the request that declared it does not resolve it. Retirement does
not hide a need: the card carries `retired: true` and reads **Declared by
@<thread> (retired)**. Answering it restores the thread and its retired
ancestors, as a typed message would. `resolve_need` withdraws a decision.

A `kind: "pr_approval"` declaration stays separate from decisions on that URL,
even with the same title. It lists as a PR item whatever the PR's state, with
that state as its chip; attaching the PR only keeps that state current. A PR the
user must act on needs this declaration: attaching it alone puts nothing on
**Needs you**. A chip is a request for attention, not permission to act. Use
`ask_question` when an answer or permission blocks work.

## Analytics

**Analytics** is a workspace-pane view beside Status board and Daily: choose it
in the workspace views, bind `open_analytics`, or have an agent call
`ui({action: "open_document", document: "analytics"})`. It charts threads over a 6 h, 24 h, 7 d, or 30 d window in 5 m, 15 m, 1 h, or 1 d buckets
(a size that would make fewer than 2 or more than 3,000 buckets is disabled):

- **Parallel sampling threads**: how many threads had a model call in flight,
  as the time-weighted average per bucket, stacked by warp in the warp's
  sidebar color (threads outside a warp are neutral), with the bucket's peak as
  a line. A thread samples from the request leaving to the call completing; two
  calls of one thread at once count once.
- **Tokens**: uncached input, cached input, cache writes, and output per
  bucket, stacked by type or by warp. A call's tokens count in the bucket where
  it completed.
- **Web searches**: searches per bucket, stacked by warp, and the threads that
  searched most in the window (up to 20, with their warp color, count, and
  newest search; a title opens its thread). Every kind counts:
  - A `web_search` query through a signed-in account counts just before it is
    sent.
  - A Serper `web_search` query counts the moment it counts against the daily
    limits, just before it goes to Serper, so a query Serper then rejects still
    counts and one refused over a limit does not, as in Settings. The daemon
    records a `webSearch` event then.
  - A provider-hosted search counts when its model call completes, from the
    count the provider reports and bills (`usage.web_search_requests` in the
    call event: OpenAI's searches, not its page opens, and Claude's).

  Searches from before these records existed are not shown.

**All / Top-level / Subagents** filters both charts and the summary; a subagent
is a thread with a parent or a delegation. The summary shows the window's peak,
threads sampling now, and tokens, agent-hours (thread-hours spent sampling),
and web searches since local midnight. The Web searches heading shows how much
of the Serper daily limit the host's usage counter has used, the same count
Settings shows (provider-hosted searches have no daily limit); it resets at that host's own midnight, so it can differ from searches
today when the window and the host keep different time zones. Each chart scrolls horizontally through the window, opens
on its newest bucket, and keeps following it until you scroll back; hovering a
bucket lists its values. The view choices are saved locally.

The daemon aggregates; the window receives only bucketed arrays. A request
starts with the store's `context` event, or a `compacting` event for a
compaction (which sends no context), and ends with its `call` event, which
carries its timings and usage. A request stopped or failed before its call
still counts until the thread's next request or the status that ended its
turn; a running thread's unanswered request counts as sampling now. The
daemon reads these events through the existing `events_kind_thread` index on
a read-only connection, keeps the last 32 days of requests as compact records
in memory, and reads only newer events on each refresh, reading everything
again when history was deleted or replaced (an archive or an import). Day
buckets start at local midnights, which the window names to the daemon, so a
day across a daylight-saving change lasts 23 or 25 hours. The page refreshes,
at most every two seconds, when the app's change stream reports a request
leaving (`context`), a measured `usage` event, or a thread change, and again
at each bucket edge; a search shows when the thread's next request, which
carries its results, leaves. An archived thread's calls and searches leave the
charts with it.

Call and `webSearch` events are not replicated between hosts, so each daemon counts only the
threads it owns. With linked hosts, **This host / All hosts** chooses whether
the daemon also asks each linked host for its own series over the host link
(each bounded by two seconds) and adds them; nothing counts twice. A host that
is offline, not yet connected, slow, or runs a build without Analytics is named
as not included; one whose build predates search analytics is named under Web
searches as not counted, and the daily limit and its use add each counted
host's.
Across hosts the peak line adds each host's peak, an upper bound, since hosts
do not share their sampling intervals; averages, tokens, and agent-hours add
exactly.
