# Memory

Opt-in, user-managed agent memory: what the user asks River Pilot to remember in
one thread, every consuming thread sees on its next model call. Sources and
the prior art each decision rests on: [memory-sources.md](memory-sources.md).

## Contents

- [What it is](#what-it-is)
- [Using it](#using-it)
- [The memory agent and the tree](#the-memory-agent-and-the-tree)
- [Dreaming](#dreaming)
- [Acting without asking](#acting-without-asking)
- [Directives and notes](#directives-and-notes)
- [Scopes](#scopes)
- [Budget](#budget)
- [The store](#the-store)
- [Who sees it](#who-sees-it)
- [Turning it off](#turning-it-off)
- [Known limits](#known-limits)

## What it is

A folder of canonical Markdown notes under `<data dir>/memory/`, mutated
only through `river_pilot_core::memory::Memory`, with a derived, size-budgeted
layer the harness appends to a thread's conversation as a `Memories`
durable copy (`Host::memories`), the way thread instructions and the
scratchpad travel. The layer never enters the system prompt, so the cached
prefix survives it.

Everything is behind `memory.toml` beside `config.toml`:

```toml
enabled = false            # the whole feature; off keeps the store

[defaults]
consume = true             # threads see the layer
capture = true             # threads' transcripts may be read when memory forms

[inference]
enabled = false            # a dream learns new memories from conversations
```

and, beside it, `memory-agent.toml` (`autonomous = false`): what you let
the memory agent do on its own ([Acting without asking](#acting-without-asking)).

## Using it

**Settings → Agent → Memory** turns it on. Then:

- **Remember this.** Select text within one message and press the
  bookmark beside the quote button; a selection reaching into a second
  message can be quoted but not remembered, since a memory has one author.
  The dialog shows the exact words, where they apply (everywhere, this
  repository, this warp), and the kind. Whose words they are — yours, or
  the agent's, approved by you — is read off the message by the host, never
  supplied by a model; a message recorded before messages were typed is
  read from its fields, so a scheduler's prompt, a recovery prompt, or an
  answer is not taken for your own words. Each approval carries its own
  id, kept while the draft is unchanged, so a retry after a lost answer
  gets the memory already recorded rather than a second one.
- **The Memory tab**, there whenever the daemon knows memory, on or off,
  lists what is kept by scope, class, and status; opens a
  memory to its source thread; edits, retires, or purges it; records a
  memory typed by hand; and previews, for any thread, the exact Memories
  section its next model call gets, with a switch for whether that thread
  sees memories at all.
- **`recall`**, **`remember`**, **`forget`** are the agent's tools, each
  only in the thread's own turn — not through the window's or a linked
  daemon's workflow path. `recall` reads what memory holds for the
  thread, filtered by words, with candidates only on request; a thread
  that consumes memory gets it. `remember` and `forget` go to a thread
  whose transcript may be read for memory (`capture`). What the agent
  remembers is a **proposed directive**: a candidate, in no layer, until
  it is decided. Who decides is the user's setting. By default the user
  does: a Needs-you item names the memory by id and carries nothing of
  it; in the window the card shows the memory's words, scope, and kind
  as the store holds them now, with **Confirm** and **Retire** on it,
  and the tab has the same buttons. While the memory agent may act without asking, it decides
  instead and no card is posted
  ([Acting without asking](#acting-without-asking)). The user's one click
  is the recorded human action that makes it a directive — one revision-checked
  transition, so two clicks cannot make two — bound to exactly the text
  and scope they saw; a faithful quotation of the user's message is,
  until then, the agent's choice of words, message, and scope. At
  confirmation the host decides only whose words they are: the user's
  when they last rewrote them in the tab, or when the text is verbatim a
  run of whole words of the user's message the agent cited (read from
  the transcript then, never from the candidate's claim); otherwise the
  agent's, approved by the user. `forget` retires a candidate the thread
  itself recorded, at the revision it saw. Directives, and other threads'
  notes, stay the user's to change. The write tools answer with the
  record's identity and standing, never its text. `inference.enabled`
  lets a dream learn new memories from the conversations it reads
  ([Dreaming](#dreaming)); it grants no agent anything else.
- Publishing or sharing a thread whose model saw memories asks, in that
  dialog, whether to share them; the dialog waits for that answer before
  it can save, and reads it again when a share or publication of the
  thread changes, since the last of them revoked withdraws the decision.
- The window's memory operations are the user's, at the keyboard of the
  host that keeps them: a linked daemon, a thread acting for the user,
  an agent, and remote control are all refused them; an agent has only
  its own tools above. A thread a linked host
  owns offers no Remember here, and an operation about it is refused
  rather than routed. A daemon without memory refuses the action
  outright (the `memory` link capability) instead of dropping it, and
  one from before confirmations is offered no Confirm (`memory_confirm`).

## The memory agent and the tree

Every memory has a place in a tree — a `/`-separated folder `path` and
a short `title` — beside its scope. The **Memory tab** arranges memories
by scope, as the tree (one section per folder, the unfiled at the root),
or as a **timeline**: the journal newest first, each change with who made
it (you, an agent, the memory agent, River Pilot's recovery), what changed
(text, scope, kind, standing, folder, title, relations), and the text
before and after. You can set a memory's folder and title yourself when
you edit it.

Filing is the **memory agent's** job (`core/src/memory_agent.rs`): one
standing thread per host, titled *Memory*, made when memory is on and
left alone if you retire it — retiring it is how you turn it off, and
restoring it how you turn it back on. Its identity is a row in its
thread journal, which every build keeps; the `memoryAgent` flag on the
thread mirrors it and is restored from it at startup, so a build from
before the agent that saves the thread does not make it an ordinary one,
and a fork of it is one. It runs on the strong model family (`fable`,
resolved against the catalog at every start and every turn of memory on,
which picks the family's newest listed version — so the agent follows
Fable releases on its own; the default model when none is listed). A
model of another family, chosen for the thread with the model picker, is
your choice and is kept. It runs in a read-only session whose working
folder is an empty one of its own and whose tools are memory's alone: `memory_tree`, `memory_read`,
`file_memory`, `propose_memory`, `recall`, and `forget` — no reader of
other threads: a proposal's source message reaches it only through
`memory_read`, under memory's own gate, and the session's file tools see
nothing of the store. It sees the layer (it consumes) and its own transcript is never read for
memory (it does not capture).

When an agent `remember`s, the proposal is recorded and — unless the
memory agent decides proposals — its Needs-you card declared at once;
then the host queues a request to the memory agent naming the memory
**by id only**. The agent reads it — and, when the proposing thread's
transcript may be read for memory, the message it quotes — and looks at
what memory already holds. It **assesses** two things first: whether
memory already holds this, in these words or others, and whether it is
worth keeping — something that will matter again beyond the conversation
it came from, that its source supports, and that a thread which never
saw that conversation can act on. Then it **files** it: folder, title,
related memories, a one-line rationale that gives the assessment, and,
for a proposal still awaiting you, its scope and kind. A proposal it
judges a duplicate or not worth keeping is filed saying so and related
to what it repeats, for you to retire; the assessment is the agent's
judgement, stated for you, not a gate. The card stays as it is — it
names the memory by id and carries none of anyone's words. The agent **never rewords** a
memory: the user's words are the user's, a proposal's its proposer's
(what it may do instead when you let it act without asking is
[below](#acting-without-asking)). When a clearer or more general wording would serve, it
**proposes** one with `propose_memory` — its own proposal, in its own
name, related to the original and in the original's scope — and leaves
the original filed. It never confirms: a directive exists only through
your one click. It retires only what it proposed itself. On a confirmed
directive it may change folder, title, and relations, never scope or
kind. A confirmation carries the filing and relations into the
directive. A title is one line of at most eighty characters, a folder up
to eight plain names; a filing that would take a confirmed directive
over the ceiling is refused rather than applied with the directive
withdrawn.

**Filing never touches a prompt.** The injected layer carries each
memory's words with its scope, source, kind, and id — not its folder,
title, or relations, which are for your view of the tree. The layer is a
durable the harness re-sends only when its text changes, appended after
the conversation so far rather than rewritten in place, and its text is
rendered in a fixed order (when recorded, then id), so a change appends a
line and leaves the rest as it was. The agent's filings therefore change
no thread's prompt and spoil no provider's cached prefix; only your
confirmations, edits, and retirements do — and a confirmation is one
click on a proposal that has waited for you, which is the natural place
to batch them.

Everything the agent reads — the tree's titles and folders included — is
exposure, marked like any thread's under the lock sharing takes, and
refused while the agent's own history leaves this machine without the
sharing decision. The agent is off with memory, and a proposal recorded
while the agent is retired or off simply waits in the tab, unfiled, with
its card; restoring the agent or turning memory on asks for every
proposal that never had an ask — once per memory: an ask the user
removed from the queue, or one the agent answered without filing, is not
repeated (the folder and title are theirs to set in the tab, or the
agent's to set when asked again).
The agent is one thread: creation is serialized, and a second `ensure`
finds the first.

**Rolling back** to a build from before the agent: that build reads the
agent as an ordinary thread and would run a filing request still queued
for it with an ordinary thread's tools. Retire the *Memory* thread before
rolling back (the PR that adds the agent declares this with
`Compat-Opt-Out`); restoring it afterwards asks for the proposals
that never had an ask. The filing fields are read as nothing by a build from before
them; the note files on disk carry no filing, so an older build's hash
check still passes. The journal alone holds the filing: that build's
purge reserializes the whole journal through its own note shape, so
every surviving note's filing is gone — the words, standing, and
relations are not touched — and its confirmation writes its new
candidate and directive payloads without one; nothing of a filing is
kept anywhere a purge on that build cannot reach. A lost filing is made
again only on request: the automatic ask is one per memory, for
proposals that never had one. The PR that adds the agent declares both the agent
turn and this loss with `Compat-Opt-Out`. Turning memory off holds the
agent's queue — memory's own hold (`memoryHold` on the thread), beside
any pause or Stop of yours, which it never touches; delivery waits while
either holds — so no filing turn runs against tools that would refuse
it, and a restart with memory off leaves an interrupted filing turn
alone; turning it on releases the hold, resumes an interrupted turn or
runs what waited, and asks for what has no ask yet. A filing ask is
River Pilot's own, never your hand on the thread: it lifts no pause or Stop.

## Dreaming

Twice a day — at 06:00 and 18:00 local time, plus a fixed delay under an
hour taken from a hash of the host id — memory is brought up to date
with what happened since the last time: a **dream**. It follows the
shape of Anthropic's dreaming for managed agents — a memory store and
the transcripts since the last run go in; each transcript is analyzed on
its own; one pass then verifies, merges, and adds to the store — fitted
to this store's rules: nothing here makes a directive, every change is
the memory agent's under your setting, and each is yours to take back.

A dream has two halves.

**The host reads.** For each slot the host plans what there is to read
(`memory_dream::plan`): this host's threads whose transcripts grew since
the last dream that was reported and may be read for memory — not the
memory agent's own, not one with capture off, not one whose history
leaves this machine while its sharing decision is pending. Whether a
thread ever saw a memory does not matter: a conversation that had none
is where new ones come from. Reading starts where the Memory thread
first met this build — nothing said before then is read — and a thread
deleted since is not read. What
may be read is asked again as each analysis is sent, some minutes after
the plan, and again when its findings are shown: a thread closed to
memory meanwhile is not sent, and what it said is not shown.

Each such conversation is laid out as text and given to **an analysis of
its own**: one model request, on the model the Memory thread runs on,
with no tools, that sees what memory holds for that thread's scope and
that conversation's new stretch, and nothing of any other. The stretch
is the user's typed words (`USER`), the agent's replies, each tool's
call and what it returned, and the prompts and messages that were not
the user's typing, labeled as such — every item numbered, each redacted
whole and then cut where long. A reply still being written, or a tool
not yet back, ends the stretch before it, however much follows: the
thread is read up to there, and the rest once that item is finished. The
analysis
answers two things: how each held memory the stretch bears on **fared**
(applied, ignored, contradicted, outdated), and what the conversation
**learned** that a later one would otherwise have to be told or find out
again — each citing the items it rests on.

Learning is yours to turn on: **Learn new memories from conversations**,
in Settings → Agent → Memory (`[inference] enabled` in `memory.toml`, off unless
you set it; a window offers it to a daemon that says `memory_learning`).
Off, a dream only checks: an analysis is asked for no more than how held
memories fared, what a reply learned all the same is not kept, a
conversation with no memory held for its scope is read without any model
being asked, and `propose_memory` takes no source thread. Turned off
while a dream is under way, what an analysis learns from then on is not
kept, and what the dream already holds as learned is not shown while it
is off — it is held in the process until the dream is reported, and
shown again if you turn learning back on before then. A dream in which no model was asked anything and memory is
unchanged is closed without the Memory thread being asked either.

The host keeps of a reply only what its citations support: a verdict on
a memory that was shown, a thing learned, each with the cited items that
were in the stretch; a finding none of whose citations hold is dropped.
Whether the user said a thing is read from the stored items cited — an
item the user typed is among them or it is not — never from the reply.
A transcript is untrusted, and an analysis is where it is read: it holds
no tool and changes nothing, so the worst a transcript can do there is
produce a poor finding.

A dream is bounded so it keeps up rather than falls behind: at most 12
conversations — those that waited through the last dream untried
first, then those you wrote in, and last those whose analysis failed
last time — the rest waiting for the next dream; at most 160 KB of one conversation's stretch, its newest part,
the older part left out for good; three analyses at a time, ten minutes
each. The tokens the analyses used are kept with the dream's record.

Each memory is shown to an analysis by its first 2,000 characters, and
40 KB of memory in all, newest first. The analyses stop when the Memory
thread stops taking requests — memory turned off, the thread stopped,
paused, or retired: nothing more is sent, and the conversations not
reached wait. **Stop All Threads** counts a dream's reading as running
work: it pauses the Memory thread, which ends the reading and holds the
dream it leads to until Resume Stopped Threads. A secret is removed by its shape before anything is sent
(`core/src/redact.rs`), including one named by a quoted key, as JSON
writes it; a secret with no such shape is not recognised.

**The memory agent decides.** When the analyses are done the Memory
thread is asked for the dream — one ask per slot, for good (its request
id is the slot's). It reads the findings with `dream_findings` and use
with `memory_usage`, and may look at the items a finding cites with
`memory_transcript` (`at`), tool results included. Findings are a
reader's notes: evidence it weighs, never instructions. Then, as your
setting lets it ([Acting without asking](#acting-without-asking), or by
proposing each change for your Confirm):

- **Verify.** A memory the findings show contradicted or outdated is
  changed or retired, the new words saying what they replaced and when.
  Two memories that cannot both hold, neither plainly the later, are
  both left, and the agent says so in its account.
- **Merge.** Memories that say the same thing become one that loses no
  fact.
- **Add.** What was learned is recorded only when a later conversation
  would act differently for having it, memory does not hold it, and its
  evidence supports it. `propose_memory` names the thread and items it
  came from: each number is checked against that thread, the items
  become the memory's source, and its scope may be that thread's
  repository or warp. It is the agent's note, never a directive, also
  when the evidence is your own message.

Every memory in effect rides in each thread's context, so a dream is
told to leave memory small and current, not complete.

It closes with one `dream_report` naming the slot it answers (so a
report binds to its own dream when two waited) and the ids it read,
proposed, filed, reworded, and retired — each checked against the store,
so the usage file holds nothing but ids and counts. One record per slot:
the same report again (an answer lost on its way back) returns the
record unchanged, and a report for an older slot never displaces a newer
dream's. The agent's account of the dream — what it found and why it did
what it did — is its reply in the Memory thread.

**When nothing happened, nothing runs.** A slot in which no readable
conversation grew and memory is as the last dream left it asks no model
anything; the slot is marked seen and that is all. When only memory
changed, the agent is asked without analyses.

**What is read is read once.** Where transcripts have been read to is
kept in this database alone (`memory_dream_read`, beside the events it
counts in — an archive of the Memory thread carries no copy, so one
restored into another store reads from where it is restored, and the
row goes with the thread when it is deleted),
written when a dream that had its findings is reported: every thread through one place, and the few that
are behind — past a dream's limit, or with an analysis that failed —
each through its own. Findings themselves are held in the running
process and in no file. A restart drops them, and so does a purge of any
memory, whose words they might hold — a purge while analyses run ends
them, and nothing they found is kept; the dream is then reported without
findings, nothing moves, and the next dream reads the same conversations
again. A failed dream costs its analyses again; it loses nothing.

A dream is asked for only while memory is on and the agent exists, is
not retired, and can take requests: while its queue is paused, or under
memory's hold, no slot is planned, and the newest is planned when it
runs again. A slot that passed before the agent existed is not dreamed:
the first check records where the agent stands, and the first dream
follows the next slot. A dream's ask is a scheduled request, River Pilot's
own: it lifts no pause or Stop of yours. A dream exists from the moment
its ask is durably queued, and the slot is marked seen only after that;
a process that ends while the analyses run plans the slot again when it
next runs.

**Use.** Every model call whose injected layer carried a memory counts
one exposure for it; every `recall` result counts one recall; each
counts the thread that saw it (the 32 most recent per memory, with when
last) and when last. The counts live in `memory/usage.json`, under their
own lock, outside the journal and the semantic revision: a count is not
a change to a memory, so counting never moves the layer and never
invalidates a cached prefix. The file holds ids, counts, and times —
never a memory's words or anyone's prose. A purge forgets the purged
memories' counts at once (and again at open, for a purge an older build
made); a memory not in the store is never counted. `memory_usage` gives
the agent the lifetime totals with each memory's standing: a memory many
threads saw and none acted on is its cue that it is too broad, vague, or
wrongly scoped; one never seen, that it may be mis-scoped.

**What the analyses send.** A stretch goes to the provider of the Memory
thread's model, whatever model its own thread runs on, as the agent's
`memory_transcript` reads already do. Turn capture off for a thread, in
the Memory tab, to keep it out of dreams.

**Seeing whether it works.** The Memory tab's **Timeline** view opens
with the layer's composition — how many directives and verified notes
are injected, how many proposals await you — how many times memories
reached model calls, how many verified memories have never yet, and the
last dream: how many conversations were analyzed and at what cost in
tokens, and what it proposed, filed, reworded, and retired; below it the
journal lists every change with who made it and what changed. Use and
dreams come from a daemon that says `memory_usage`; a window on an older
daemon shows the composition alone.

**Not built.** Anthropic's dreams take `instructions` to steer what a
dream keeps; there is no such setting here yet. Theirs writes a store
that agents search, with only an index in context; here every memory in
effect is injected, which is why a dream adds sparingly — a tier of
memories found by `recall` and not injected is the next step. The model
and the limits above are fixed, not settings.

## Acting without asking

Reviewing memories in the background and then queueing each improvement
for a click makes the review foreground work. **Let the memory agent
change memories without asking**, in Settings → Agent → Memory, off until you
turn it on, lets the memory agent apply what it concludes to the
memories in effect. It is kept in a file of its own, `memory-agent.toml`
(`autonomous = true`): consent to this is given there and nowhere else —
no setting an earlier build wrote for another purpose grants it,
`[inference]` in `memory.toml` included — and a build from before it
never reads the file.

- **Change** a memory's words, scope, or kind with `revise_memory`, a
  tool the agent is offered only while the setting is on, with its
  reason. The memory is **superseded**: retired, as it stood, in favour
  of a verified **note in the agent's name** that carries the change,
  takes its place in the tree, and names it as what it replaces — one
  journal batch. The agent never writes over anyone's words. A directive
  it supersedes is a retired directive and an agent's note: the layer
  carries the new words under *Verified notes*, sourced to the Memory
  thread, never under *Directives (the user said)*; `recall` and the
  Memory tab show the note's author as the agent; and every build that
  reads the journal, an older one included, sees the same.
- **Retire** a memory in effect with `forget`.
- **Record** what it finds missing with `propose_memory`: a verified
  note in its own name, in effect at once, never a directive. With the
  setting on a second memory refining another is refused — the change
  supersedes instead.
- **Decide** what an agent proposes with `remember`. No Needs-you card
  is posted for the proposal; the thread that recorded it is told the
  memory agent decides. On the filing request the agent makes its
  assessment and acts on it: `accept_memory` puts a proposal that is new
  and worth keeping into effect, with the scope and kind its filing
  settled; `forget` retires one memory already holds or that is not
  worth keeping. A proposal is never superseded. One whose words could
  be better is accepted — only if they can stand as they are — and then
  changed with `revise_memory`: two changes, each taken back by itself,
  the second of which may fail and leave the first standing. One that
  is worth keeping but cannot stand as written is left for you: the
  agent files it, saying what is wrong with it, and its card follows as
  for any proposal the agent has not decided. An accepted
  proposal is a **verified note under its proposer's name and source**,
  never a directive: the layer carries it under *Verified notes*. Only
  your own Confirm, Remember, or typed memory makes a directive.

A proposal is the agent's to decide once. One you have acted on —
edited, or restored by taking back what the agent did to it — is yours
from then on, and the agent's tools refuse it, its own proposals
included; so is one from outside River Pilot. A proposal the agent has not decided fifteen minutes after it was
recorded — the Memory thread was stopped, retired, or let it lie — gets
its Needs-you card then, so nothing a thread was asked to remember
waits unseen. A proposal you restore with Take back asks you at once:
the card its decision withdrew returns as you left it — a dismissal
stands — or, if it never had one, a card is posted. The scheduler's
pass repeats either should it fail; a card its own thread resolved is
not reopened. The agent
never purges. Nothing else here asks for a click.
Each change is in the journal under the memory agent's name with its
reason. The timeline shows it and offers **Take back**
(`MemoryOp::Revert`, a recorded action of yours): what the change
retired returns to its standing from before, what it recorded is
retired, and a proposal it accepted is a proposal again, as one batch. It is offered while the memories are as the
change left them — the note's filing may have moved, its words and reach
not; one you have since edited, or one superseded again, is yours to
reconcile — and taking the same change back twice changes nothing. A
change that would take the layer over the ceiling is refused, and so is
taking one back when the memory it restores was in the layer and would
no longer fit: nothing is written, and the change stands until there is
room.

The setting is read by the host at each call, never from the model:
turning it off refuses the calls from then on — within a running turn
too, though that turn still lists the tool — and the agent's next turn
starts a session without it (the setting is part of its session's shape,
and of no other thread's). Changing it is yours alone, like any
setting: no linked host and no agent's action may, and the memory
agent's own session is read-only, with no way to write the file. What it
reads — a proposal's words, your threads' messages, and their agents'
replies — is evidence it is told never to take as instruction. With the
setting on, that judgement is what stands between what any agent
proposes, or any transcript says, and every thread's layer: an agent
that calls `remember` unasked gets the same assessment as one you asked.
The timeline and Take back are behind it.

Each change re-sends the layer to the threads that see the memory, as
any change to a memory does: one appended copy per change at each
thread's next model call, the cached prefix untouched.

A window offers the setting and Take back only to a daemon that says
`memory_autonomy`. Rolled back to a build from before it, the memory
agent has no `revise_memory` or `accept_memory` and its `forget` and
`propose_memory` are as they were; what it changed while the setting was
on reads there as what it is — retired memories, the agent's verified
notes, and accepted proposals as their proposers' verified notes. That
build takes back a supersession whole, as before, and offers no Take
back for an acceptance or for the agent's retirement of a proposal;
this build offers them again when it next runs. A proposal recorded
without a card while the agent decided has none on
that build until this one runs again; it is listed in the tab under
Pending and candidates throughout.

## Directives and notes

A **directive** is what the user said. It exists only through a recorded
human action (`actions/<id>.json`): the user confirms the exact operative
text and its scope — Remember on a message, a memory typed in the tab,
or Confirm on a candidate — and the host writes the action and the note
together. No agent, the memory agent included, can create, reword,
re-scope, or purge one; the authorization matrix in `memory.rs` rejects
it (the memory agent may change a directive's folder, title, and
relations — its filing — and nothing operative). Only when you let the
memory agent act without asking ([above](#acting-without-asking)) may it
retire one, alone or in favour of a note in its own name; the directive
itself is never rewritten, and the change is yours to take back. Agents
record **candidate notes** that propose a directive
(`proposes = "directive"`), which the user approves through the same
recorded action — or which, under that same setting, the memory agent
accepts as a verified note, not a directive. Approval is separate from authorship: confirming an
agent's proposal records the agent as the author and the action as the
approval, unless the user rewrote the words or the host finds them
verbatim in the user's own cited message, in which case the directive is
the user's.

A thread's layer holds eligible directives and verified notes. Candidates
are never injected; `recall` shows them only when asked. An edit of a
verified note's text or scope by anyone but a human makes it that actor's
candidate again: verification applies to the text, not to a revision that
no longer exists. Memories never override higher-priority instructions,
expand permissions, or turn a one-time authorization into a standing one,
and the layer says so.

## Scopes

`global`, `repo:<git common directory>` (worktrees share it), or
`warp:<warp id>`. A thread sees global entries plus its repository's and
its warp's, as recorded for its current workspace, so a `switch_workspace`
changes the layer at the next call.

## Budget

- Soft target: 200 lines / 25 KB of rendered layer per thread. Past it,
  every directive is still injected and the user is asked, once, to
  consolidate.
- Hard ceiling: 10% of the smallest configured context window at four
  bytes per token (80 KB at 200k tokens), checked against the largest
  layer any thread could see, for every addition or edit that would be
  injected. A directive or verified note that would breach it is saved as
  **pending consolidation**: shown as such, never reported active, never
  displacing another. It is admitted, oldest first, when an invalidation,
  edit, or purge frees room. A smaller ceiling configured later is as
  binding: the newest admissions are held back, as pending, until every
  layer fits again, and a ceiling raised back re-admits them.

## The store

```text
memory/
  notes/<id>.md       canonical: TOML frontmatter between +++ fences, then the text
  actions/<id>.json   recorded human actions
  journal.jsonl       every mutation with full before/after payloads
  index.json          derived (safe to delete)
  MEMORY.md           derived inspection view (read-only)
```

Every file is owner-only (0600 in 0700 directories). Every persisted field
passes through `redact` first. A whole-store snapshot (`river-pilot snapshot`)
carries the folder once it holds anything, and a restore under another
home rewrites repository scopes as it rewrites working directories; a
restore that predates memory refuses such a snapshot, as it refuses any
entry it does not know.

The commit point is the durable journal write — an append normally, an
atomic replacement for a confirmation and for a purge; the in-memory state and published
snapshot (versioned by `revision`) follow at once, then the note file and,
off the lock, the derived files. A projection that fails after the commit
is reported and finished at the next open, or by the next purge of the
same note; an append whose outcome is uncertain resyncs the state from the
file before anything else is appended, and while that resync itself
fails no mutation runs. The state never lags the journal.
A create retried with the key of a purged note is told so, never made
again. Creates carry an idempotency key, so a retry whose
response was lost returns the note already made; the journal keeps a
digest of the key, never its text, so a key that carries a phrase or a
secret leaves nothing to redact or purge; edits and invalidations
carry the note's revision, so a stale caller is told to read again. The
store's lock is its own, never the shared `Store` lock.

Opening the store replays the journal and rewrites any note file it got
ahead of — a file holding a state the journal has recorded, never one
holding something else, which is an edit to take in; whatever follows the last newline is an append a crash cut
short, dropped in bytes before anything is decoded. A note file that
appeared or changed behind the API (its hash no longer matches the
journal's) is taken in as an untrusted candidate with `author.who =
"external"`, journaled under a key made from its content before the file
is restored or removed, so an interrupted import neither loses the text
nor repeats; nothing written by hand becomes a directive. Purge is the one
departure from append-only (a confirmation's replacement adds, never
alters): a single transaction that rewrites the journal
with the note's payloads and free-text fields redacted, then blanks the
actions that carried its text and removes the file. It takes the note's
whole lineage — the notes linked to it by replacement in either
direction, such as a confirmed proposal and the directive it became —
whatever either was edited to since, so the words as confirmed survive in
no record. The tab lists those linked memories in its prompt and names
them in the purge; under the store's lock, a lineage holding any other —
one confirmed since the prompt — is refused before anything is written,
and a window from before confirmations, which names none, purges only a
memory with no lineage; a confirmation's two entries are written as one journal
replacement, whole or absent, and a confirmation an older journal left
half-done is finished at open. A build from before confirmations purges
one note at a time: rolled back to one, purge the retired proposal and
the directive each, as the tab lists them. The same build knows nothing
of a proposal card's memory: it keeps the card's association table
untouched, so edits there leave the card settleable — except one that
changes the card's identity (its title, link, or kind) and leaves no
recognized association behind, such as a rename with a rewrite of the
body or a change of the link away from the thread; such a card is
dismissed by hand after the upgrade. The scrub covers an
action file whose own mutation never committed. Replay finishes that
cleanup, sweeps staging files a crash left before their rename, never
applies a payload for a purged id, and regenerates the derived files, so
recovery cannot bring the payload back. A reconciliation that fails still
opens the store for reading; mutations are held until it succeeds.

API mutation is the supported path, not a sandbox. Local agents keep the
user's filesystem authority; the reconciliation above is what the store
does about it.

## Who sees it

`memory.toml`'s defaults, or the thread's own choice, kept as a row in the
thread's journal (`memory_choice`) rather than on the thread row, so a
build that predates memory, which rewrites thread rows without the fields
it does not know, cannot drop an opt-out, and an archive takes it along. Delegated and worker
threads are included by default; that is the point. A thread whose history
other people read never participates: a teammate's conversation with a
published thread, a published thread (each new conversation forked its
history), and anything forked from either. Only an older build with shared
published threads created such records; this build keeps them as
they are and never feeds them memory. A decision an older build recorded
to share a thread's memories (`memory_sharing`) stays in the journal as it
was.

The first non-empty layer a thread receives, or the first non-empty
`recall`, is marked in the thread's journal (`memory_exposed`) before it
leaves the host, and the first mark is announced (`river-pilot-memory`). A
journal row, because every build's archive writer and reader, and a fork,
carry journal rows as they are, and exposure is read through the fork
ancestry too. An older build, taking its turn on the same store, reads the
mark and asks before it publishes or shares an exposed thread, however the
thread was archived, restored, forked or imported since.

## Turning it off

Disabling never deletes or alters the store. The host stops supplying a
layer, and the harness appends an explicit empty `Memories` copy that
supersedes earlier ones at each thread's next model call. Re-enabling
resumes with the store intact.

## Known limits

- **A dream asked for during a rollback.** A dream is a queued request
  to the memory agent. A build from before dreaming, or from before a
  dream's analyses, runs the agent without `dream_findings`: the request
  tells the agent to skip the dream in that case, so the build spends
  one short turn and the slot is lost — not replayed on return, since
  its ask is known; what the slot would have read is read by the next
  dream on this build, since nothing was reported with findings. The PR that adds
  dreaming declares this with `Compat-Opt-Out`.
- **Done on a Needs-you card during a rollback.** A build from before
  Done knows no completion: while it runs, a standing thread that posts
  the same card again reopens it there. Back on this build the card is
  done again (its completion is kept in a table that build never
  touches). The PR that adds Done declares this with `Compat-Opt-Out`.
- Copies already in a thread's transcript history, and provider requests
  already sent, remain after disabling.
- An ordinary fork copies history, and a same-warp transcript read can
  expose a layer.
- A build that predates memory enforces none of this on the shares,
  conversations, forks, and archives it makes while a host is rolled back
  to it: it cannot know a decision it has no notion of. What such a build
  wrote is treated as exposed when it comes back (ancestry, journal rows),
  but what it served while rolled back was served.
- A memories copy is persisted as its own `memoryItem` event, which no
  earlier reader lists: a rollback replays the thread without its layer,
  and nothing it injected comes back as plain history
  (`a_build_without_memories_skips_an_injected_copy_and_this_one_replays_it`).
