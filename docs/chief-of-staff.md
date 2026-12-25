# Chief of Staff

A Chief of Staff is one persistent River Pilot thread that runs your projects
through worker threads and brings you only what needs you.

## Contents

- [Set up](#set-up)
- [Copy someone's setup](#copy-someones-setup)
- [Change it](#change-it)
- [How it works](#how-it-works)
- [Appendix: run your threads on another host](#appendix-run-your-threads-on-another-host)

## Set up

1. Install River Pilot (see [Install River Pilot](install.md)).
2. In a new thread, send `/chief-of-staff`.
3. Right-click the thread and choose **Acts for me**.
4. Read the standing orders it proposes on Needs you, and approve them, or
   say what to change.

Your orders stay on this machine, in `~/.agents/skills/chief-of-staff-policy/`.
To keep them in a Git repository instead, name it in step 2 (`/chief-of-staff`
with a checkout or a repository to clone). The thread then opens a pull
request there, and merging it adopts the orders.

## Copy someone's setup

The same steps, with step 2 as `/chief-of-staff copy <dir>`, where `<dir>`
is the folder of their policy, on this machine or in a repository. It asks
you which of their lanes you run and each lane's budget, then proposes the
copy for you to approve.

## Change it

Tell your Chief of Staff. It proposes the change on Needs you and writes
it once you approve, or, for orders in a repository, opens a PR.

## How it works

Send `/chief-of-staff` in a thread, then right-click it and choose **Acts
for me**. The agent renames the thread, makes it persistent, puts it in a
`Staff` warp at the top of Active, and drafts your standing orders. It
writes nothing until you adopt them: approving them on Needs you writes
them to `~/.agents/skills/chief-of-staff-policy/commissions/chief-of-staff.md`,
or, when you named a policy repository, merging the PR it opens there does.
Orders you adopted before stay where they are. `/chief-of-staff copy <dir>`
copies another user's policy directory and starts each of its commissioned
standing threads instead.

Built-in skills behind it:

- `/chief-of-staff` — a persistent coordinator that reads watch digests,
  delegates work, tracks PRs, and keeps open loops in its scratchpad. It
  answers other threads' questions only within your delegated authority and
  asks you when a decision or permission blocks work.
- `/janitor` — a persistent standing thread that removes worktrees whose
  work is safe in git and merges the default branch into conflicted
  branches the coordinator names.
- `/warp-captain` — a persistent coordinator for one warp. It gives each
  writing worker a worktree and branch, relays facts, merges validated
  branches within your grant, runs integration checks, and sends its caller
  one line per change.
- `/ship` — a worker's path from a finished branch to a merge-ready PR: spawn
  a `role: "reviewer"` thread, resolve blockers, open the PR, and follow CI
  and review with `pr_status` and `watch_pr`.
  Passing checks and review does not itself authorize a merge.

### Decision dock

A thread's open decisions sit in a dock over the message box, not in the
transcript. With several open, the dock starts as its heading, the count
of open decisions; click it to open the list. A lone decision starts open,
without taking the keyboard, unless you folded the dock over it. Each row is one decision: its priority
and its question, and the warp of the thread it names (`about`) when that
thread is in one. A decision that names no thread shows no warp: the window
does not guess what a decision or a reply is about. Rows run by priority, `p0`
first and those without one last, each priority in the order asked. The list shows four
closed rows and scrolls for the rest. Click a row to open it to its context
and its card; a lone decision shows open. Only you close an open row: it
stays open, with what you typed, when more decisions arrive. The **×** on a
closed row is **Ignore**.

An answer you send from the dock shows at once at the end of the transcript,
as your message with its question, and stays there: it has one tick until
the thread reads it and two after. A decision closed without an answer stays
where it was asked.

A commission is a markdown file whose first line is `warp · model · tick ·
kill criteria` and whose rest is a standing thread's instructions. Each
standing thread loads its file with `set_thread_instructions { file }`, so a
role changes by changing its file, adopted the way the orders were. The default orders ask before merging,
deploying, or anything that touches production or costs money.

The reviewer `/ship` spawns runs on the configured reviewer model; see
[The reviewer model](agents.md#the-reviewer-model).

## Appendix: run your threads on another host

Click the host chip in the status bar, choose **Manage hosts…**, and add a
machine you reach over SSH under **Hosts**; River Pilot offers to install its
daemon there if it is missing. Then choose **Make default** beside it. New
threads then start there; see [Hosts](hosts.md).
