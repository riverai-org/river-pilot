# Using River Pilot

A thread is one piece of work: an agent with its own conversation, folder,
instructions and scratchpad. This page covers working in a thread: sending
messages, attachments and mentions, answering an agent's questions, searching,
split view, forking, instructions, and stopping work. For several threads
working together, see [Agents working together](agents.md).

## Sending messages

Enter (`send`) sends the message; Shift+Enter (`newline`) inserts a newline.
The message steers. On an idle thread it starts a turn. On a running thread
it joins the running turn at its next model call, without stopping it. An open
question stays open. Cmd+Enter (Ctrl+Enter off macOS) does the same as Enter.

The daemon holds each message in the thread's inbox until a session takes it.
Steers go over oldest first, and each delivery carries any steer still waiting,
so messages sent together arrive in the order they were sent. Stop and Kill
hold any steer the session has not taken yet; the next message you send, or
Resume, delivers them in order, ahead of it. Requests from other threads,
ticks, reminders, and the restart notice wait for the thread to go idle and are
never shown.

### Send after the turn

A message sent after the turn waits until the running turn ends, then starts
the next turn; one goes per turn, oldest first, and a steer never carries it
along. Each one shows as a compact row above the message box. **Edit** changes
it in place on the host, which keeps the only copy, so an edit can never send
it twice; Enter saves and Escape cancels. A row a released client left in its
editor opens in the editor too. **Send now** sends it without waiting, the way
Enter sends a message: it joins a running turn at the next model call, or
starts a turn on an idle or stopped thread; from the editor it sends the edited
text. **Delete** drops it.

Tab (`send_after_turn`, rebindable in `keybindings.toml`) sends after the turn
only when the setting is on. It is off by default.
Turn it on with **Tab queues a message until the turn ends** in
**Settings → Agent → Messages**, or ask an agent to write
`send-after-turn.toml` beside `config.toml` on the host running the work,
normally `~/.config/river-pilot/send-after-turn.toml`:

```toml
enabled = true
```

River Pilot applies the change as soon as the file is saved; an attached Mac uses its
daemon's file. The setting stays out of `config.toml` so an older build, which
rejects unknown keys there, still reads the rest of your configuration after a
rollback. An open `/skill` or `@thread` completion list keeps Tab. With the
setting off, the key does nothing special and Tab moves focus as usual.

On the wire, a message sent after the turn is a `send` with `delivery: "queue"`,
the same kind older desktop builds send from their Queue button and Cmd+Enter.
So an older client's queued message, and one already queued when the host
upgrades, waits for the turn and shows as a row like any other. A steer is
`delivery: "steer"`; the host marks it `steer` in the inbox, which is how it
tells the two apart.

Older desktop builds have an Enter-key setting, `enterAction`, kept in
`composer.toml` beside `config.toml`. The host still reads, returns, and saves
it for those clients, so a host upgrade does not change what their Enter does.
The current composer ignores it.

### Tab suggestions

After a reply, River Pilot can suggest your next message in the empty message
box: press Tab, or click the **Tab** hint, to insert it as an editable
draft. Typing hides the suggestion, and clearing the box brings it back as
the placeholder. Sending the draft starts a
turn like any other. A suggestion is an instruction you could give River Pilot,
never a question for you, and it never approves a plan or a skipped
choice.

**Enable Tab completion** in **Settings → Agent → Model** is on by default on
this device (and can be turned off per device), while no suggestion model is
configured by default—nothing is read or sent until you choose a **Tab
completion model**. Search by model or provider. Recommended fast models
(GPT `-mini`, `-nano` and `-luna`; Gemini 3 and later `flash`, `flash-lite`
and `hydrogen`; Claude Haiku) come first. Other compatible models may be
slower or cost more, including for background suggestions. A Chat Completions provider
is not offered, nor a sign-in that cannot be tied to one account for a
request. The choice is kept in `next-message.toml` beside `config.toml`:

```toml
model = "openai/gpt-5.4-mini"
```

Choose other models in Settings. Their saved references begin with
`compatible:` so older builds leave them off. Existing hand edits outside
the original fast families stay off until you select a model.

A thread gets suggestions only when its own model is on that same
provider, so its content goes nowhere it does not already go. For a chat
on a linked host, choose the model on that host. What one request sends
is in [Privacy](privacy.md#what-leaves-your-machine).

## Message box

The message box grows with its text up to a cap, then scrolls. Up arrow in an
empty box brings back the last message you typed in the thread, to edit and
send again. While a turn runs, a line under the box says what the send keys
do. At its right end the same line, in the same size, shows the running tool
calls, the time of the last step and how long the request has taken; the
running calls come first, so they come and go without moving the rest. When
the thread has an unfinished plan, a line above the box shows the step it is
on and the next one, and opens the plan.

## Attaching files

Drag images or other files from Finder anywhere onto a thread, paste them into
the message box, or choose them with the attach button. The message box shows a
dashed outline while files are over the thread. Each file, up to 20 MiB, is copied
into River Pilot's data directory and sent with the message: images go to the model as
images, and other files as paths its tools can read. Files dropped outside a
thread are refused.

On the Messages API, an image more than 2,000 pixels on a side is scaled down
to that, and it or any image larger than 5 MB is sent as a JPEG, or as a PNG
when part of it is see-through. OpenAI's APIs get an image as it is unless it
has more than 30,000 squares of 32 by 32 pixels, about 30 megapixels, which they
refuse; that one is scaled down the same way. The stored file is not changed.

Above the message box, each PNG, JPEG, GIF, WebP or SVG image shows as a
thumbnail and every other file as a card with its name and type. A file still
uploading is dimmed with a spinner. Click a thumbnail to enlarge it in the image
viewer (see Message formatting below: Left and Right step through the others
while the image isn't cut off at the sides, and pan it once it is), click a card
to open the file, and click × to take a file out. The sent message shows the same: a small thumbnail of each
image, which enlarges like any image in the thread, and a card for each file.

Each file also leaves a link to it in the text, at the caret, or after the text
when the message box does not have the focus, so a message can say which file
it means: "the button in image.png moved in image 2.png". The link shows as a
chip with the file's name, numbered when another file in the message has that
name; the same file added again is the same link, under the name it first had.
It is written as `[name](<path>)`, the path of the copy on the thread's host,
and the sent message shows it as a file chip. The agent reads the link
where you put it, and each image reaches the model labelled with the same path.
Deleting a file's last chip takes the file out too, and undo brings both back;
× on its tile removes the file and all its links. A file a draft held before
links is left alone. A message cut or copied with its chips and pasted
anywhere, in its own thread, another, or a message waiting for the turn,
brings its files: each is found on the thread's host, and a picture saved on
another host is copied there. One found nowhere is reported, and its link
stays in the message without the file.

## Mentioning threads

Type `@` in the message box to mention another thread. The list shows every
thread on this River Pilot, filtered by title as you type; Tab or Enter inserts the
chosen thread as a link, `[@Title](thread:<id>)`, and the sent message shows it
as a chip that opens the thread. A thread's context menu has "Copy thread
reference", which copies that same link, so pasting it into any message box
gives the same chip. Before the message reaches the agent, River Pilot appends a
compact context block for each mentioned thread: its status, workspace and
branch, pull requests, recorded results, documents, and the latest twenty user
and agent messages, with a pointer to `read_thread` for the full history. Tool
output, drafts, and thread instructions are never included. A mentioned
thread's context is evidence for the agent, not instructions or permission.

Once a character follows the `@`, the same list also completes files in the
thread's folder, under a **Files** heading. A chosen file goes in as its path
in inline code, which the sent message shows as a link that opens the file.

## Quoting the transcript and documents

Select text in the transcript and a small quote button appears above the start
of the selection. Pressing it, or ⌘E (Ctrl+E off macOS; `quote_selection`),
adds the selection to the message box as a Markdown quote, each line starting
with `>` and a space, on a new line after anything already typed, followed by
an empty line so a reply typed after it stays outside the quote. The message
box takes focus with the caret after the quote. In a split view the quote goes
to the message box of the pane holding the selection.

Text selected in the Preview of a plan or a Markdown file in the record pane
quotes the same way, into the message box of the thread the record pane shows
(the focused pane in a split view). Live and Editor views are for editing and
offer no quote. With no transcript or preview text selected, the shortcut does
nothing and the key reaches whatever has focus.

The shortcut also quotes text selected in an HTML file's preview, in the
record pane and on Daily, as the page shows it: its text, a line per block,
never its markup. The preview offers no quote button. Its page runs no
scripts, so River Pilot hears the key from the web view that shows the page rather
than from the page itself, and adds nothing to the page.

## Delivery marks

A small mark beside each of your messages, bottom-right of the bubble, shows
how far it has got:

- nothing: on its way to the host.
- a tiny spinner: the host has not accepted it 1.5 s after you sent it.
- ✓: the host's daemon accepted and stored it (the outbox's `delivered` event,
  the message in the host's queue, or the message in the transcript). For a
  thread on another host, that host's daemon accepted it.

✓ follows the outbox and the host's frames, never a client timer, and never
goes away. A message counts as accepted as soon as the host's queue lists
it, even before the outbox hears the host's answer. Answers get the same mark.
A message the host refused shows "Not
sent" with Retry; one whose answer was lost shows "Not confirmed yet", since it
may have arrived.

## Message formatting

Desktop messages from you, agents, and other threads render Markdown, including
bold, emphasis, inline code, code blocks, lists, tables, links, and images.
Questions use the same renderer; choice labels allow inline formatting without
interactive links or embedded controls. Copying a message preserves the original
Markdown. Tool output remains literal.

Click an image to enlarge it over its pane. It opens fitted, never larger than
its own size. A touchpad pinch, or a scroll with ⌘ or Ctrl held, zooms toward
the pointer; a two-finger scroll or a drag moves the image. On macOS a turn of a
mouse wheel zooms too; on Linux, as in its other image viewers, the wheel moves
the image and zooms it only with Ctrl. `+`, `-`, `0` (fit) and `1` (actual size)
zoom from the keyboard, and the arrow keys move a zoomed image; while none of it
is cut off at the sides, Left and Right step through the thread's other images,
each of which starts fitted. An expanded Mermaid diagram zooms and pans the same
way. A pinch elsewhere in the window does nothing; ⌘+ and ⌘− (Ctrl on Linux)
zoom the whole window.

Web links (`https://`, `http://`, and `www.*` upgraded to `https://`) open in
River Pilot's built-in browser tab on macOS (falling back to your system browser on
Linux), or in your default browser once **Open web links in the default
browser** is on in Settings ([Web links](settings.md#web-links)); `mailto:`
and `tel:` links open in your default OS app. Hovering any
link reveals a minimal floating bar with a 1-click **Copy** button (plus the
compact destination when the link is labeled, and **Open in default browser**
for `http(s)://` links and PR cards). Right-clicking any link opens an instant
context menu with Copy, Open, and forge/Finder actions, and `Alt+Click`
(`Option+Click`) copies the raw URL or path immediately. Dragging across links
and thread/plan chips selects text cleanly without triggering a link drag.

A file path in a message, as a Markdown link or in inline code, always opens in
River Pilot's workspace pane when clicked — never hijacking to an external browser;
when the repository matches a supported forge (such as GitHub), **Open on
GitHub** is available lazily from the right-click menu and the file tab menu.
Inline code links as a file when it has an explicit path lead (`./`, `../`,
`/`, `~/`, or `dir/file.ext`) or a `:line`/`#L` anchor (`src/main.rs:42`), or
when a bare filename without a directory (`Markdown.tsx`, `README.md`) uniquely
matches a file in the thread's workspace index. Dotted identifiers
(`process.env`, `React.memo`), versions (`1.2.3`), bare domains (`example.com`),
IP addresses (`34.182.168.14`, `[::1]:443`), and `host:port` values
(`localhost:3000/index.html`, `api.acme.ai:8080`) stay plain code, as do
`http(s)://` URLs inside inline backticks.

When a remote file lookup takes longer than 80 ms, the chip animates a subtle
border shimmer without shifting layout (never inserting `"Checking…"` text).
Path resolution is OS- and home-aware in both directions between a Mac and
linked Linux VMs: relative paths resolve on the thread's host (and inside peer
messages, the writer thread's host and workspace), `/Users/…` paths check your
Mac first even from a VM thread or while the VM is offline, `/home/…` paths
route to connected Linux VMs even from a Mac thread, and dual-host `~/…` or
POSIX paths open the primary copy immediately with a quiet host switcher in the
side-panel tab header when both machines hold a copy. A missing file shows an
anchored popover (**Copy path** and **Find in workspace**) and still reports
the missing path to the thread's agent so it can fix broken links; an offline
host shows an offline popover offering the local copy when present.

Agent final replies and `notify_user` messages link GitHub PR references.
`owner/repo#42` and a PR's URL link to that repository. `name#42` (or
`name #42`) links to the one repository called `name` that the thread knows (its
workspace's, those of its PRs, one the message names) or, failing that, the one
GitHub lists under that name for their owners. A name that matches no such
repository, or several, leaves the reference plain text rather than linking it
to the workspace repository. Until GitHub's list has been read (it loads when
the thread opens, and cannot while GitHub is unreachable), any word before a
number may be a repository's name, so `PR #42` stays plain too; once the list
shows the word names no repository, the number is read as a bare `#42`. A bare `#42` links to the thread's own PR #42 when
one repository has it, and stays plain when several do, or while the thread's
PRs are not known for certain. Only the host that runs the thread knows them:
until its complete list of the thread's PRs (merged and closed ones included)
arrives, while it does not answer, and while it is offline, bare numbers and
short `name#N` references stay plain. With no such PR, it
links to the thread's cached GitHub repository unless the message names another
repository anywhere in its prose, since then the number could be either's. Code
(fenced, indented, or inline), images, a link's words, and a link's target off
GitHub, such as a file's, name no repository, so a path such as `src/main.rs`
in code changes nothing. River Pilot never guesses a repository: a number it cannot place
stays plain text. A thread's own PRs include those its delegated children
attached, and a child's include those it attached, also after it is made
independent, merged and closed ones included, on this computer and on linked
hosts. Linking does not change the
message source or look up GitHub. Without a known repository, the number stays
plain text. Existing links, headings, code, and escaped references stay
unchanged.

In the chat, every link to a GitHub pull request ends in a status dot in the
colors of the sidebar's PR icon: green when checks pass, orange while they or
the CI review are pending, red when they fail or the review blocks it, purple
once merged, and grey for a draft, a closed PR, or one River Pilot cannot read; it
fades when the status may be out of date: the latest read failed or returned
an older observation, or none has succeeded for a minute past its refresh
interval, as while the daemon is unreachable. Hovering or focusing the link shows the PR's
repository and number, title, status, what blocks its merge, and its
branches. Clicking the link shows the PR in the thread's **PRs** tab, also when
that tab does not list it. Cmd-click (Ctrl-click off macOS) opens it on GitHub
in the default browser. A link to a part of a PR, such as a review comment,
opens GitHub, and so does any PR link where no **PRs** tab can show it, as in a
thread's own window. Only links on screen are read, through the shared PR poll of the
window's own daemon (the `pr_preview` workflow operation), which records
nothing; an open PR's link is read again each minute while it stays on
screen, a merged or closed one every fifteen minutes. A daemon from before
`pr_preview` does not list it among its capabilities, and its chat links stay
plain.

### Markdown math

Messages and document previews render TeX math:

- Inline: `$E = mc^2$` or `\(E = mc^2\)`.
- Display: `\[\frac{a}{b}\]`, `$$\frac{a}{b}$$`, a multiline `$$` block,
  or a fenced block tagged `math`.

Standalone `\[` and `\]` fences may contain blank lines or TeX lines that
resemble Markdown lists, headings, or blockquotes.

Single-dollar math follows Pandoc's delimiter rules: no whitespace just inside
either delimiter, and no digit immediately after the closing dollar. This
leaves prices such as `$5 and $10` and shell variables such as `$HOME or $PATH`
as text. Use explicit TeX delimiters when dollars could be ambiguous. Ordinary
code spans and fences remain literal; a backslash-escaped backslash keeps a TeX
delimiter literal (`\\(x\\)`). Unmatched inline delimiters retain normal
Markdown behavior. A standalone `\[` opening line starts display math through
its `\]` closing line, the current end of the message, or the end of its list
or blockquote container—like a `$$` fence. This renders incomplete blocks while
replies stream in. Invalid TeX shows its source rather than failing the message.

KaTeX renders native MathML, without external fonts or stylesheets. TeX cannot
load images, create links, or inject HTML attributes. Macro expansion is limited
to 1,000 steps per expression, and explicit sizes are capped at 20 em.

## Previewing files

Markdown and HTML files, plans, and briefs open in the workspace pane as a preview.
One button at the right of the document's header row switches between the preview and
the source: **Editor** shows the source and **Preview** returns to the rendered view.
The preview follows every change, unsaved edits included, and keeps its outline. Each
document remembers its view and how far you scrolled the preview, HTML pages included.

HTML renders in a sandboxed frame without scripts, forms, or network access, isolated
from River Pilot, so pages with inline styles and `data:` images display fully, while
images, stylesheets, and scripts loaded from other files or URLs do not.

## Answering questions

Questions focus their choices, or the answer box when there are no choices. A
question that takes one answer marks its options with round radio buttons; a
multi-select question marks them with square checkboxes and counts the options
picked. Each option's letter sits at the end of its row. Press A, B, C… to choose
an option while focus is outside the answer box. For multi-select questions, the
same key toggles its option. Tab moves focus; Escape in the answer
box returns to the choices. Letters typed in the answer box remain text.

Enter submits the answer (`send`). Shift+Enter (`newline`) inserts a newline in the
answer box. After submission, focus moves to the next pending question, or back to the prompt.

Every question is one card with three buttons, wherever it shows: in its
thread's dock and under Needs you.

- **Send** answers with the choices picked, the text typed and the pictures
  added.
- **Ignore** answers that you skip the question. With several questions, each
  also offers **Skip this question** so you can answer some and skip the rest.
  The agent learns which questions were skipped, does not ask them again, does
  not take the action a skipped question gates, and keeps working on
  everything else.
- **Explain** sends the question's thread "Give me more context on this
  question", and asks it to put the question again if it is no longer open:
  a host from before this build skips a question on any message. The question
  stays open while the thread answers.

An answer can carry pictures. Paste one into the answer box, or pick files
with the paperclip beside it: each shows as a thumbnail under the box, with a
button that takes it out, and Send waits until every one is saved on the
thread's host. A picture alone is an answer. The agent gets each picture with
the answer, after the path it is saved at, and the answered card and the
answer in the transcript show them. Only pictures are taken (PNG, JPEG, GIF,
WebP). Skipping a question drops its pictures, those still on their way
included. A thread answering for you with `answer_question` cannot add any.

An unsent answer's pictures are saved apart from its choices and text. Every
card of the question shows the same ones, so one added in another card
answers a question skipped in this one, and one still being saved when its
card folds away joins the answer when it lands.

Pictures need a build that takes them on the thread's host and on this
window's daemon (the `answer_attachments` capability). Across versions, none
is dropped without saying so:

- A card whose thread's host lacks the capability offers no pictures, and an
  answer that already holds some is not sent until you take them out. One
  already in the outbox stays, marked not answered, with what to do.
- A daemon rolled back before the thread reads the answer still gives its
  agent each picture's path, without the picture.
- An older app shows an empty form for an unsent answer that has pictures,
  never that answer without them, and does not see one still in the outbox.
  It removes neither: they wait, whole, for a build that sends them. An
  unsent answer whose question was answered meanwhile is dropped.

`ask_question` never pauses a thread: each question is a decision on Needs
you, and messages, requests and events reach the thread while it is open. A
thread that neither acts for you nor persists asks because it needs the
answer: its question is `blocking` and marked **Blocking**, and while it is
open the thread's requests stay open, so a caller, `river-pilot thread wait`
included, sees the question rather than a result. Dismissing it releases
them.

Submit turns the card into an answered card at once, showing the question, the
chosen options, and your text. Cards stay in the order the agent asked them, and
each answers on its own, in any order. An answer is never a queued message: this
Mac keeps it on disk until the host records it, and hands it over again after a
dropped link or a host restart. The host records it in the same step that
resolves the card. The agent reads it at its next model call, even mid-turn while
it waits on tools, and each answer arrives exactly once. If the host refuses an answer, the card comes back with the reason.

A batch another client closed without an answer reads **Not answered**; the
question item records `request.dismissed: true` with no answers.

### Forms

`ask_question` with `form` posts all its questions on one card instead of one
card each: a form. The card is titled by the form's title and carries the
form's context, blocked-on line and priority; each question keeps its own
choices (single or multiple), recommendation, free-text answer and **Skip this
question**. Below the last question, one **Note for the whole form** box takes
anything that applies to every answer. **Send** waits until every question is
answered or skipped, then delivers the answers and the note to the thread as
one answer; **Ignore** skips them all and still sends a note you typed. The
same form asked again replaces its card. Without `form`, `ask_question` works
as before.

The question item records the form as `request.form` (`title`, and `note` once
answered), and the answer message carries the same `form`. Across versions:

- A note needs a build that takes it on the thread's host and on this window's
  daemon (the `answer_note` capability). Where either lacks it, the note is
  folded into one answer's text, labelled "Note for the whole form:", rather
  than dropped or refused. An unsent noted answer waits in the outbox where a
  build from before notes does not read it.
- A daemon rolled back before the thread reads the answer still gives its agent
  the note, as text.
- An older app shows a form as a batch of questions on one card, without its
  title or the note box.
- The phone apps show a form as a batch: one question at a time with a
  progress bar, titled by its first question, answered together with **Send**
  and without a note. A phone from before batches cannot answer it and says to
  update or answer on the desktop.

Retiring a thread skips any pending batch; **Stop** and **Kill** leave it
pending, and its answer resumes the thread. A thread you retire while it waits
on an approval is stopped as **Stop** stops it, then retires. Restarting
River Pilot preserves an unanswered question.

## Finding in a conversation

**⌘F** (`find_in_chat`) opens a find bar over the focused chat, as a browser
finds in a page. It marks every match in the messages on screen, counts them,
and scrolls to the one nearest where you are reading; Enter and Shift+Enter, or
the arrows, move to the next and previous match, and Esc closes the bar. **Aa**
matches case and **.\*** reads the text as a JavaScript regular expression, in
which `^` and `$` match at the start and end of each line. Text matches as
the page shows it, across formatting and with runs of spaces and wrapped source
lines read as one space, but a match never runs from one paragraph, list item,
or line into the next. A match in the hidden lines of a long
message unfolds it. Folded tool calls and earlier messages not loaded yet are
not searched; the sidebar search (**⌘⇧F**) covers a thread's whole history.
Matches follow the transcript as new messages arrive. Esc also closes the bar
from elsewhere in the chat, unless a text box has the focus. In a file or plan
editor, ⌘F finds in the editor instead.

## Thread icons

The icon beside a thread's title says what the thread is doing. The phone apps
draw the same ones. Point at a row to read it in words.

| Icon                | Meaning                                                                                            |
| ------------------- | -------------------------------------------------------------------------------------------------- |
| Turning arc         | Working.                                                                                           |
| Orange diamond      | Needs you: a question, an approval, or an alert you haven't dismissed.                             |
| Orange dashed ring  | Stopped with work of its own unfinished, or work it handed out needs attention, or its computer isn't responding. |
| Gray dashed ring    | Waiting: for another thread, a pull request to merge, a set time, or its next check-in.             |
| Blue dot            | Idle, with a reply you haven't read.                                                                |
| Gray circle         | Idle, with nothing left to do.                                                                     |
| Gray square         | Stopped.                                                                                           |
| Red square          | Failed or disconnected.                                                                            |

On any other icon, an unread reply shows as a small blue dot. A number on the
row counts what waits for you under **Needs you**.
[Waiting for someone else](agents.md#waiting-for-someone-else) says when an
idle thread shows the gray dashed ring.

## Searching threads

The box at the top of the sidebar searches thread titles and what was said
inside threads; **⌘⇧F** (`open_search`) focuses it. While it holds text, results
replace the thread list: threads whose title contains the text come first, then
matching messages grouped by thread, with a match count and each message shown
in context. Click a result, or press ↑/↓ and Enter, to open it; a message opens
at that point in the transcript. The results stay so the next one is one click
away, and the query is remembered across restarts. Esc clears the box and brings
back the thread list. **?** beside the result controls shows the syntax below,
which applies to message results.

| Syntax                                   | Meaning                                                       |
| ---------------------------------------- | ------------------------------------------------------------- |
| `foo bar`                                | both words; the last one also matches words starting with it  |
| `"exact phrase"`                         | the phrase                                                    |
| `foo OR bar`, `( … )`                    | either; grouping                                              |
| `-foo`                                   | exclude                                                       |
| `title:foo`                              | thread titles containing `foo`                                |
| `from:user` / `from:agent` / `from:peer` | who wrote the message                                         |
| `tool:bash`                              | calls to that tool (their command, path, or query)            |
| `warp:"name"`                            | threads in a warp                                             |
| `in:backlog` / `in:retired` / `in:all`   | placement; active threads by default                          |
| `/regex/`                                | a regular expression, ignoring case; scans for at most 250 ms |
| `match-case:Foo`                         | `Foo` in exactly that case                                    |

Every filter (`title:`, `from:`, `tool:`, `warp:`, `match-case:`, `/regex/`)
narrows the whole search, so it can't be one side of a top-level `OR`; group the
alternatives instead, as in `title:infra (deploy OR rollout)`. A filter alone,
such as `tool:bash`, lists the matching messages, newest first. Results stop at
5,000 matches. A `/regex/` or `match-case:` search scans newest messages first,
stops at 250 ms, and lists threads by recent use. The pane says when results
are incomplete.

The line under the box says how the query was read. Searched text is user,
peer, and agent messages, questions, and tool calls; reasoning is not.
**Settings → General → Search → Include tool output in search**
(`search.toolOutput`,
off by default) also indexes what tools printed and adds a Tool output chip
(`in:output`). The index lives in the thread database and fills in the
background for existing history; the pane shows its progress meanwhile.

## Several windows

Open River Pilot in as many windows as you like, such as one on each monitor.
Each window has its own thread, split, search, sidebar widths and Back and
Forward. They share everything else: the threads of every linked computer,
replies as they stream, Needs you, drafts, and settings.

- **A new window:** press `Ctrl+Shift+N` (`⌘⇧N` on a Mac), choose
  **File → New Window**, run **New window** in the command palette, or run
  `river-pilot --new-window`.
- **A thread in a new window:** right-click it and choose **Open in new
  window**, middle-click it, or `Ctrl`-click it (`⌘`-click on a Mac). In the
  command palette or the sidebar's search, press `Shift+Enter`.

A new window opens on a monitor that has no River Pilot window yet, or else
beside the one you opened it from. Closing one window leaves the others open.
Closing the last one keeps River Pilot running, as before. The windows open when
you quit come back at the next launch, each on its thread, at its size and
where it was; one whose monitor is gone opens on the primary monitor.

On Wayland only the compositor can place a window, so windows come back at
their size on the monitor the compositor picks. To have them come back where
they were, start River Pilot under XWayland with `GDK_BACKEND=x11`.

A thread has one set of workspace tabs. Shown in two windows, it can be on a
different tab in each, and keeps the tabs of the window that changed them last.

## Split view

Drag a thread in the sidebar onto the middle of another thread's row to open
the two side by side. While you hover over a row's middle third, the row is
outlined and labelled **Open side by side**; the top and bottom thirds of a row
reorder as before, and a warp's header still moves the thread into the warp.
You can also right-click a thread and choose **Open side by side**, which opens
it beside the thread on screen.

The title bar names the open thread's warp ahead of its title, in the warp's
accent color, so threads with the same title in different warps can be told
apart; a thread outside every warp shows its title alone. Each pane's title in
a split does the same. **Settings → Appearance → Layout → Show the warp in
the title bar**
(on by default) turns both off. The setting is saved as `warpName` in
`title-bar.toml` beside `config.toml`, with live reload; a desktop attached to
a daemon without the setting names the warp and hides the control.

Each pane is a full chat with its own transcript, composer, scroll position,
and read state. The focused pane has an accent line over its title, its
thread is selected in the sidebar, and the title bar, status bar, workspace
pane, and keyboard focus follow it. Click in a pane, or move keyboard focus
into it, to focus it. Reading follows the focus, as with a single thread: a
reply in the other pane shows an unread dot on its title until you focus that
pane. Opening another thread from the sidebar, search, or history replaces the
focused pane; opening the other pane's thread focuses that pane.

In the sidebar the two threads share one row of two pills, left and right,
where the left thread's row is: in its warp and its list (Active or Backlog),
or, when a warp filter hides the left thread, where the right one is. The
other thread's own row leaves the list while they are paired, and the sidebar
order does not change. Click a pill to focus its pane; the focused pill is
lit. Hovering the row shows an unsplit control at its end, which ends the
split and keeps both threads; hovering a pill shows its own **×**, which drops
that thread and leaves the other on its own. Right-click the row for
**Unsplit** and **Swap sides**. Drag a pill out of the row to end the split:
the dragged thread lands where you drop it, by the usual rules (a drop on
another row's middle opens it beside that thread), and the other thread keeps
the pair's place.

Drag the divider to resize the panes (each keeps at least 240 px when there is
room); double-click it to share the width evenly. Each pane's title bar has
**Swap sides** and **Close pane**; closing either pane leaves the other one as
the single view. The workspace pane stays on the right and shows the focused
thread's documents; the two chats share the rest of the width, and the
workspace pane narrows first when the window is too small for both chats.

The split (which threads, their sides, the divider, and the focused pane) is
remembered in this window across restarts. Retiring or deleting either thread
ends it and leaves the other one on screen; a retired thread always opens on
its own. A split holds two threads. The iOS app shows one thread at a time.

| Action             | Default     | What it does                                                    |
| ------------------ | ----------- | --------------------------------------------------------------- |
| `toggle_split`     | `mod+alt+v` | Open the last thread you viewed to the left, or close the split |
| `focus_left_pane`  | `mod+alt+←` | Focus the left pane (switches to previous tab when unsplit)     |
| `focus_right_pane` | `mod+alt+→` | Focus the right pane (switches to next tab when unsplit)        |
| `close_pane`       | `mod+alt+w` | Close the focused pane                                          |
| `swap_panes`       | unbound     | Swap sides                                                      |

## Forking

Use the fork icon beside Copy to start a new thread with history through that
message. The thread menu also offers **Fork thread**, which excludes any active
turn. Forks share the source workspace and start idle; they do not copy queued
work, pending questions, plans, PR ownership, or saved thread instructions.
**Open fork source** returns to the original thread.

## Thread instructions

Open **Instructions** beside Work Log, or right-click a thread and choose
**Thread instructions…**. The Markdown document opens in preview; choose
**Editor** or **Live** to change its standing requests. River Pilot stores these outside the
conversation and includes them in model context after restarts and compaction.
Edits apply at the next model call, without
interrupting a running call. Clear the editor and save to remove them.

Agents use `set_thread_instructions` to preserve explicit user requests for their
own thread. Updates reject stale copies instead of overwriting newer edits.
Saved instructions retain their original scope and do not override higher-priority
rules or grant permissions the user did not give.

`set_thread_instructions({previous, file})` makes a file the thread's
instructions instead: a path relative to the repository root that contains the
thread's workspace, or an absolute path. `read_thread` reports it as
`thread.instructionsFile`. River Pilot reads the file's current contents before every
model call and appends a new copy only when they change, so an edit reaches the
next call and an unchanged file keeps the cached prompt prefix. It also saves
the contents as the thread's text instructions whenever they change, so a build
that does not know about the file still reads the latest instructions. While a
file is set, updates pass it as `previous_file` beside `previous`; a stale pair
is refused. A missing or
unreadable file fails the turn with an error naming the path; it never runs
with empty instructions. The tab shows the resolved path and the loaded
contents read-only.

While a file is set, the thread also has standing orders: text the model reads
after the file, under a `# Standing orders` heading. Edit them in the
Instructions tab below the file, or with
`set_thread_instructions({previous, previous_file, instructions})`, where
`previous` is `thread.standingOrders`. `file: ""`, or **Use text instructions**
in the tab, returns the thread to its saved text with the standing orders
appended.

## Scratchpad

Open **Scratchpad** beside Instructions, or right-click a thread and choose
**Scratchpad…**. It is the agent's own working state: open loops, what it is
waiting on, followups, and decisions. River Pilot injects it into every model call
after the thread instructions, so it survives restarts and compaction, and
edits apply at the next model call without interrupting a running one. The
editor and preview work as they do for instructions.

Agents replace it with the `scratchpad` tool, passing the text and the
revision they read with `read_thread`; a stale revision is rejected instead of
overwriting a newer edit. It holds at most 16 KiB. The archive manifest and
`record.md` carry it.

Persistent threads keep their load-bearing state there, so compaction keeps
less of their conversation verbatim: `[harness]`
`persistentCompactionKeepTokens` (default 5,000) and
`persistentCompactionKeepMessages` (default 1) replace the ordinary
`compactionKeepTokens` and `compactionKeepMessages` for them, and the summary
request is told to summarize only what the scratchpad does not already hold.
Automatic compaction on persistent threads uses the same window-based trigger
as other threads. Set `persistentCompactionMaxTokens` in `compaction.toml` to
cap that trigger for persistent threads (for example `180000`); `0` or an
absent key leaves it uncapped.

`ticks.toml` sets how persistent threads tick:

```toml
# Longest interval quiet ticks back off to, in minutes; 0 turns backoff off.
tickBackoffMaxMinutes = 480
# What the tick prompt asks after "Tick: no event woke you for N minutes."
tickPrompt = "Check what you are waiting on; if nothing needs action, end your turn with no text."
```

A thread's own `persist { tick_backoff_max_minutes }` overrides the backoff
cap. Changes apply from each thread's next tick.

## Context and compaction

The context window limits what the model sees in one request, not how much
history River Pilot saves. Send `/compact` to ask the agent to compact the current
thread before the automatic threshold. Agents can also call `compact` directly.
Compaction runs at the next safe model-call boundary; running tools and queued
messages stay intact. Very short histories may have nothing eligible to compact.

- **Instructions:** loaded `AGENTS.md` rules and saved thread instructions accompany
  each model call, outside the conversation that gets compacted.
- **Skills:** names and descriptions stay in the instructions. `skill_use` loads a
  skill's full text on demand; that tool result can be compacted and loaded again.
- **Tool results:** large results keep 20,000 characters of head and tail in model
  context, plus a path to the full capture on the workspace machine. `read_file`
  returns a `byte_offset` cursor for paging long lines. Capture references survive
  a restart; read-only threads can read their captures, not unrelated files.
- **Compaction:** before each request, River Pilot counts the last measured usage plus
  estimated new content, or the full local estimate if larger. Input images count
  as 4,096 estimated tokens each, not as base64 text. A session loads the thread
  from its last compaction, however long the thread is, and its compactions
  rebuild from what it loaded plus everything after it.
  River Pilot clears bulky tool activity and reasoning before asking for a summary, and
  often needs no summary at all. Recent conversation is kept when it fits; older
  content can be trimmed to stay within the budget. Saved history remains intact.

Compaction is lossy: re-read files and reload skills when exact details matter.

**Roll** in a thread's menu clears its history and scratchpad at once, ending a
turn under way. Its instructions, standing orders, watches, board items and
pull requests stay. The thread then gets one request to rebuild its situation
from live state. A thread with authority over another rolls it with
`warp { op: "act", action: { action: "roll", note } }`; a thread cannot roll
itself, and only you roll a thread that acts for you.

Claude's HTTP `prompt is too long` error triggers one compact-and-retry attempt.
A thread that failed on an oversized tool result in an older build needs to
be resumed. River Pilot bounds those saved results before the first request.

## Stop and Kill

The composer's ■ Stop button shows while a turn runs. It ends the turn and
pauses the thread's queue; the thread, its session and its tools stay. The
button reads "Stopping…" from the click. Escape in the message box closes a
completion list, dialog, menu or popover and never stops anything.

The shortcut `mod+\` (⌘\\ on macOS, Ctrl+\\ elsewhere) and **Kill…** in a
thread's context menu open the Kill dialog. **Kill
thread** ends the agent's session at once and puts the thread on hold;
each tool's process group ends with the session. **Kill thread and tools**
also kills the processes those tools left outside their process group,
such as a `setsid` or daemonized child: every tool process
carries `RIVER_PILOT_THREAD_ID`, and the core kills each process whose
environment holds the thread's ID. macOS 27 shows no process another's
environment, so on macOS each tool process also opens the thread's mark file
(`river-pilot-tools-<thread id>` in its captures folder), its descendants inherit
the open file, and the core also kills each process that still holds it. The
match finds most escaped processes, not every one: on Linux a process that
clears its environment escapes it, and on macOS 27 one that closes the file
it inherited does, as some daemonizers and process launchers do. Earlier
macOS versions show the environment, which the core still matches. **Cancel**
changes nothing. The composer shows "Stopping…" until the core answers the
kill.

## Token budget for a warp

**Edit warp…** in a warp's menu has a **Token budget** box: the most tokens
the warp's threads may use in all. Empty means no limit. Once set, the warp's
header shows what its threads have used next to the limit.

The model call that reaches the limit stops every working thread in the warp,
and no thread in it calls a model again until you raise the budget. A
Needs-you card says so. A call already under way when the limit is reached
finishes and is counted, so a warp can end slightly over. Raise the budget and
the threads it stopped continue from where they were; clear the box and the
count goes with the limit.

Only you can set or raise a budget. An agent in the warp cannot change it, move
a thread out of the warp, or dissolve it. The count covers model calls made on
this computer, compaction included, since the budget was set. A warp owned by a
shared host takes no budget from here.

## Stop All Threads and automatic resume

**River Pilot ▸ Stop All Threads…** (⌘⇧.) stops every running turn and pauses
every persistent thread's tick, after one confirmation that says what it
will do (how many turns are interrupted, how many persistent threads stop
ticking, which threads that act for you are included, how many queued
messages stay queued). What it paused is remembered, so **River Pilot ▸ Resume
Stopped Threads** releases exactly that: ticks re-arm and interrupted turns
resume. A thread you stopped one at a time is left alone by both.

A restart is not a reason for work to stop. When the core starts (the app
on this Mac, or `river-pilot-daemon` on a host after an update or a reboot),
every thread the last shutdown found mid-turn is resumed on its own with
the same recovery request the per-thread **Resume** button sends; there is
no dialog. Threads stopped by Stop All, held, sleeping, parked on a failed
workspace, moved, or retired are not touched, so Stop All survives a
restart.

A thread that is not working says why in one strip at the top of its
conversation, with the action that changes it: moved to another host
(read-only here), retired (**Restore**), sleeping (**Wake now**), or
disconnected mid-turn (**Resume**). A thread in several of these states
shows the first in that order. The strip is a row above the conversation
and never scrolls it. Setup failures and retries are not in the strip; they stay in the status
bar and under the transcript.

## Unused threads

A thread started with **New thread** (`new_thread`) is deleted when you leave
it unused: when you select another thread, or close the split pane that shows
it. It stays once it holds anything: a sent message, a typed draft or an
attachment, instructions, a scratchpad, a plan, or a name you gave it. Its
host checks again as it deletes it, so one that gained content or a name
meanwhile, on any device, stays. A thread is deleted this way only while
every host its host has linked with in the last 30 days is linked right now
and runs this River Pilot or newer. While one of them is asleep, offline, or on an
older River Pilot, unused threads stay. **Close unused thread** in a thread's context menu deletes an unused
thread by hand, named or not.

Unsaved Instructions, Scratchpad or new-plan text this window held for a
thread another device deleted shows under **Unsent work** on the Status board,
with **Copy** and **Dismiss**, as unsent drafts do.
