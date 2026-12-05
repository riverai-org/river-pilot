# Privacy

River Pilot runs on your machines and keeps your threads there. Out of the box it
sends nothing anywhere except what your model providers need to answer, the
update checks described below, and, during first-run setup, one question
about a hosted account's launch offer ([Launch offers at
setup](#launch-offers-at-setup)). This page lists every flow that takes data
off the machine, and how to delete what River Pilot keeps.

## What leaves your machine

**Settings → Privacy** gathers every flow that takes data off the
machine. River Pilot's own reporting, usage analytics, telemetry and traces,
each has its own switch there, off by default, and on first launch one
card asks about each this build offers, all unchecked. A build that offers
none never asks and says so. Everything else is listed with a link to its
own settings: model providers (each thread's messages, shared files and
tool output go to its model's provider, which River Pilot also asks for its
model list and checks answers; a provider you sign in to may also offer data
sharing of its own, which shows under "Shared with providers" in its own
words, off until you turn it on: [Data sharing a provider
offers](providers.md#data-sharing-a-provider-offers), and may report your
account's percentage-only usage limits when you are signed in: [Usage limits
a provider reports](providers.md#usage-limits-a-provider-reports)), web search (hosted search sends nothing
beyond what the provider already receives; Serper gets search queries
only with a Serper key), memory, linked hosts (direct SSH by
default; optional Iroh routing is off until enabled, see [Host links over
Iroh](#host-links-over-iroh)), phones (off
until you let them connect; see [Phones](#phones)), and the archive folder,
plus GitHub through your own `gh` (listed alongside them). Under "Data on this machine" it also says
what River Pilot keeps locally, including, for phones, the keys they check this
computer by and, for each paired phone, its public key and the id made from
it, its name and platform, the model, system and app version it reports,
how and from what address it last connected, the public address it reports
for itself, and when it paired and was last active.

**Enable Tab completion** is on by default on desktop (and can be turned off
per device), while no model is chosen by default in **Settings → Agent**.
Until a model is chosen on the thread's host, nothing is read or sent for
them (on a linked host that already has a model configured, suggestions and
background prefetch run unless **Enable Tab completion** is turned off on
this device). Once a model is chosen and Tab completion is on, after a reply
in a thread on that host, one small request goes to the chosen model, under
your own key or sign-in for its provider. A suggestion may be prepared in
the background when a thread goes idle, or once a reply finishes while
background tools or delegated threads keep running, so it is ready when you
open the thread: at most two at a time, by the daemon that runs the thread, a linked
computer's included, which this device tells whether its Tab suggestions are
on. A suggestion prepared in the background is the one shown when you open
the thread, not asked for again. The request holds:

- the thread's recent messages: the request and reply just finished, and
  at most the four exchanges you typed before them. Each side is read up
  to 256 KiB and sent as an excerpt that keeps its beginning and end: up
  to 4,096 bytes of the request and 6,144 of the reply just finished, and
  up to 1,536 and 2,048 bytes of each earlier one. An earlier exchange
  longer than 256 KiB, or one that carried a file, is left out;
- the thread's instructions, when they are 4,096 bytes or less;
- for a turn that answered a Needs-you card (a choice, free text, or both,
  in a batch of 1 to 32 questions whose answer is 64 KiB or less): the
  message you typed before it, and whether you skipped a choice. Neither
  the question nor your answer is sent;
- for a turn that built a plan with **Build**: "Implement the plan:" and
  the plan's title ("Implement the reviewed plan." when it has none), in
  place of the build's own message;
- whether an active plan, of 128 tasks or fewer, waits to be built; a plan
  of more tasks is not counted. No plan or task text is sent but a built
  plan's title, as above.

The request just finished may be one you typed, one you sent into a turn
already running, one that ran a skill, or one that resumed after an
interruption (using the original request, not the recovery notice). The reply
may be the turn's final reply or a message it sent you on the way and paused
or ended on—including while an earlier background tool or delegated thread
continues running (marked only by a boolean `backgroundWork` flag); work it
finished or left running in the background, a tool call or its reasoning, is
not sent and does not stop a suggestion. A card that waits for you to approve
a pull request does not stop one either.

No suggestion is made for a request or reply just finished longer than
256 KiB, for instructions longer than 4,096 bytes, for an answered card
outside the bounds above, or while a plan has a task in progress or a plan
not yet built was changed after the reply. Any number of active plans may
be open. No file, image, tool output or other thread's content is sent: an
image attached to the request just finished is named only as `[image]`,
and any other file as `[attachment]`, its name and path left out. A suggestion goes only to the provider the thread's own turns
already go to: a thread on another provider gets none. A Responses or
Interactions request asks the provider to keep nothing (`store: false`),
and no request carries anything that ties it to the thread. A suggestion
is held only in memory, at most 64 of them, and is forgotten when you
delete local history. The daemon also keeps in memory, for at most 128
threads, how each thread's latest suggestion went: its text, or why there
was none (a failed request's error, any URL's credentials taken out), also
forgotten when you delete local history. Only a development build's daemon
gives this out, to the Debug inspector of a development build's window or
of a linked computer's; a release build's daemon neither offers nor answers
the inspector, and a release build's window has none. River Pilot logs only
whether a suggestion came back, never its text, and turning suggestions off does not recall one request
already sent. Requests through a ChatGPT sign-in count toward its usage.

The window itself loads nothing from the internet and contacts no
analytics host: its content security policy allows only the app's own
files and its connection to the app. Usage analytics, while on, go from
the window to its app and from the app to its daemon, which alone sends
them to Mixpanel.

## Phones

Phones are off until you allow them in Settings → Connections → Phones.
While they are off, River Pilot runs nothing for them and contacts no relay or
lookup service.

While phones are allowed, the computer and its phones talk over Iroh,
encrypted end to end between keys only the two devices hold. They connect
directly when they can. Otherwise their traffic goes through a relay:
n0.computer's public relays by default, your own `iroh-relay`, or none, as
you choose there. A relay, and anyone on the path, sees both devices' IP
addresses and endpoint ids, when they connect, and the size and timing of
every packet, and can link a phone's sessions over time. It never sees the
content: no pairing code, key, thread or prompt. While phones are allowed,
this computer also stays connected to its home relay, which sees that it is
online and its address. With lookup on (n0's DNS by default), this computer
publishes which relay it is on, never its IP addresses, and a phone's lookup
shows the lookup server which computer it asks for, and from where. Router
port mapping is off by default; if you turn it on (Settings → Connections →
Phones → Advanced → Router port mapping, or `portMapping = true`) while
listening on every network, River Pilot asks your router to forward one UDP port to
this computer so phones can reach it directly. River Pilot asks for a lease of at
most 2 hours (1 hour over PCP); a router may grant a longer one. Once phones
or port mapping are off, River Pilot stops renewing the mapping and your router
drops it when its lease ends.

A computer that allowed phones before an update to this connection is moved
to n0.computer's public relays by the update, so its phones also work away
from its network. Settings says so once; choose your own relay or none
there to stop it.

While phones are allowed, Settings → Privacy → "Where your data goes" names
the relay this computer stays connected to, where a phone's connection may
start or stay, says it sees both devices' addresses and the timing of their
traffic, never its content, and, with lookup on, that this computer
publishes which relay it is on there, never its addresses.

The list of paired phones stays on this computer. It is never replicated to
linked hosts, sent with usage analytics, or sent anywhere else. Revoking a
phone deletes its row and everything about it. Usage analytics, while on,
count the buttons of Settings → Phones by name only (such as `phone_allow`),
never a phone's name, model, address or digits.

## Host links over Iroh

Host-to-host SSH links over Iroh (`river-pilot/ssh/1`) are off by default.
Until you enable an outbound Iroh route (**Reach over Iroh** in Settings →
Connections → Hosts, or `river-pilot daemon hosts reach <host>`) or allow an
inbound computer (`river-pilot daemon hosts allow <endpoint>`), River Pilot
starts no Iroh endpoint for host links and contacts no relay or lookup service.

When enabled, Iroh is only the network path to the remote computer's local SSH
server (`127.0.0.1:22`, or `sshPort` in `iroh-hosts.toml`). SSH still checks
host keys against your `known_hosts` and authenticates with your own SSH keys;
the SSH stream travels inside an end-to-end encrypted Iroh QUIC connection.
Direct-SSH fallback is enabled by default (`fallbackSsh = true`): if Iroh fails
before the link becomes ready, River Pilot falls back to direct SSH
automatically without bypassing SSH host-key or authentication failures.

Host links share the daemon's Iroh endpoint and relay and lookup settings with
[Phones](#phones) (`connections.toml`). Computers connect directly when they
can; otherwise their traffic goes through a relay (n0.computer's public relays
by default, your own `iroh-relay`, or none, as configured in `connections.toml`,
or in Settings → Connections → Phones when phones are allowed). A relay and
anyone on the path see the same metadata as for phones — both computers' IP
addresses and endpoint ids, connection timing, and packet sizes — never the SSH
stream or thread content. With lookup on, a computer with allowed inbound
computers or outbound Iroh routes publishes which relay it is on, never its IP
addresses.

Allowed computers and outbound Iroh routes stay on this computer in
`iroh-hosts.toml` beside `hosts.toml`; they are never replicated to linked
hosts or sent with usage analytics. Revoking an allowed computer removes its
entry and closes its live `river-pilot/ssh/1` connections immediately, and
**Full reset** removes `iroh-hosts.toml`.

## Update checks

**Check for updates automatically**, on by default and shown checked on the
first-launch card, lets an installed River Pilot read this project's GitHub
releases over HTTPS soon after it starts and about every 15 minutes, so GitHub
sees your IP address and app version (falling back to `GH_TOKEN`,
`GITHUB_TOKEN`, or your `gh` sign-in only when GitHub won't serve the release
without one, such as for a private repository or when its anonymous limit is
reached). Off (`automatic = false` in `updates.toml` beside `config.toml`),
neither the app nor its self-healing installer checks on its own; **Check for
updates** still does.

## Launch offers at setup

A hosted account the first-run setup offers may come with a launch offer
that its service can switch off after a build ships (`[offer] url` in its
preset). While setup is shown, the daemon asks that address once per window,
over HTTPS, whether the offer is on, and setup shows the offer only if the
answer says it is. The request carries nothing of yours: no account, key,
thread, or identifier. The service sees only your IP address and the
question. A build whose first-run offers name no such address asks
nothing, and nothing is asked once setup is done.

## Usage analytics

Usage analytics report which commands, views, buttons, completions and
links you use to a Mixpanel project: the build's (`RIVER_PILOT_MIXPANEL_TOKEN`, see
[Build-time settings](releasing.md#build-time-settings)), or your own project token, set in Settings →
Privacy, which wins. With neither, nothing is offered. The choice is
`usage` in `telemetry.toml`, your token `usageToken`, and their version
`usageVersion`; see [What usage analytics send](#what-usage-analytics-send).

### What usage analytics send

Usage analytics report which commands, views, buttons, completions and
links you use, so the ones nobody uses can be removed. A command counts
only where it did something: one turned down, or one that opens a page,
view, dialog or field that shows already, is not counted. The host's daemon
sends them to Mixpanel's US servers, to the project above, and only what
the installed desktop app of a host where you turned them on hands it; a
test build, the dev server and the phone app never report. The window
keeps nothing and talks to nothing but its app: no Mixpanel library, no
key in its storage, no cookie.

The host's daemon holds the choice and your token together, under one
version (`usageVersion` in `telemetry.toml`). Only an on you chose in the
app, which the daemon recorded with a version and an install id, is
consent: a bare `usage = true` written in `telemetry.toml` by hand is no
answer, which deleting history or changing the token never turns into
one, and River Pilot asks. Settings that hold no answer, as a new install's do,
keep usage analytics off until you turn them on. The choice lives in
River Pilot's settings folder, not its data folder, which holds the host's id:
settings restored from a backup, or kept for a new data folder, keep the
choice they hold, on included, until you turn them off there. The daemon
raises the version on every change, applying each change and telling
every window in that order. A full reset keeps
the version rising: it leaves `telemetry.toml` holding the next one, with
usage analytics off. The Privacy switch, the first-launch card, and saving
or clearing a token of your own each ask the daemon for a new version
(`set_usage`). **Full reset** turns them off in its window at once, and
records the off as the daemon admits it, with a new version, writing only
inside River Pilot's settings folder, never through `set_usage`. Deleting local
history raises the version too, with a new install id, and leaves them as
they were; nothing else changes them. Deleting history and changing the
token carry over usage analytics as the daemon recorded them last, whole:
of `telemetry.toml` and what the daemon holds, the one at the higher
version, its answer, token, install id and version together, so an older
on or an older project that a restored backup puts back in the file never
comes back. At equal versions the file's, unless only the daemon's says
off. A full reset does not need the settings it deletes to be readable:
where `config.toml` or `telemetry.toml` cannot be read, it records its off
from what the daemon holds. A daemon from before `usage_events` is never
handed an event.

The app alone decides whether a window's events go to its daemon: a window
keeps no state of usage analytics of its own. It shows what the app tells
every window (whether it reports, whether an off waits, the daemon host the
app is bound to, and whether that daemon holds them on as the app read it,
under a number the app raises on every change), and
hands every event, tagged with that number, and every choice you make, with
that number and that daemon host, to the app. The app follows the daemon
its link reaches as the link comes up, before any window hears of it, and
reads what that daemon holds on each connection, from that daemon's own
answer on that connection (`usage_state`); what it read on one connection
counts on no other, and the daemon's settings as every window hears them,
which say nothing of the connection they came on, only make it read again
where they name a later version.

Each window hands every choice to the app at once, as you made it: with
the number of the app's state it showed you and the daemon host it named
then, never a later one. Settings never keeps a change of usage analytics
to save later: its switch shows the app's state, each click goes to the app
at once, and one the app does not save is said there and dropped, never
sent again (not by **Done**, nor on closing); you click again to choose
again. One that never reached the app is said the same way. Either is said
beside the switch, also once Settings is reopened, until a later one is
saved or the app holds what you chose, however it came to: the switch
shows what the app holds, so the next click sends what you see. The same
goes for the project token. The app alone decides what each comes to, one at a
time under its lock, in whatever order they reach it, and never moves a
choice to a later state than the one you made it in. It takes an on only
for the daemon it was chosen for, while its link reaches that daemon, and
only where nothing changed since the window showed what you chose over: an
on chosen before an off, chosen in any window, is not saved ("Usage
analytics stay off: they were turned off after this was chosen"), nor one
chosen before what the daemon holds changed, and you turn them on again. A
**Full reset** counts as an off. A token is ordered the same way: one chosen
before an off, a full reset or another token change the app took is not
saved ("it was changed again after this was chosen"). The app reads all of
that again as the on or the token is queued on the link, and the link's
writer reads it once more each time it tries to put out the call's first
byte, a full pipe's wait included: what holds it then keeps it from leaving
at all. An answer to a request asked before a
full reset began or ended is never taken as what the daemon holds. A choice
that fails changes nothing. The daemon is the backstop:
an on carries the version the app read, and the daemon refuses an on
chosen before the last off or full reset it recorded; turning off is
always taken. That mark only ever rises: every write of usage analytics, a
full reset's cleanup included, keeps it. Turning off needs no proof: a
`usage = false` in `telemetry.toml`, written outside River Pilot or restored from
a backup, with any version, none, or one that does not read, counts as an
off chosen when the daemon reads it, once; only an on needs a version. A
`telemetry.toml` that is a link, as a dotfile manager keeps one, is read
through the link wherever the daemon reads it, and written through it by
every change but a reset: an off there is an off. One that does not read at all, such as a link to nothing, a
directory or a file that does not parse, counts as off: no on is taken,
and no token or opt-in is saved, until it reads again. Turning off is
still recorded under a new version, and written: over a file that does not
parse or that you cannot read, which an off that reads replaces; where the
file cannot be replaced (no room on the disk for another beside it, a
folder that takes no new file, a file mounted there), written over the
file itself in place: emptied first, so a write cut short leaves no answer
or a part of the off, never the on it held; or, where nothing can be
written there that River Pilot can read back (a read-only disk, a file you
cannot write, a link to nothing, a loop of links or more links than the
system follows, or anything but a regular file in its place: a folder,
also one mounted there, a pipe, a socket or a device), held in memory
until the path takes it, which a restart before then loses. A full reset
writes its off over the file in place the same way where it cannot replace
it. Turning usage analytics on, or saving a token, is never written in
place: an off asked for with a new token, where it cannot replace the
file, is written or held with the token the file already has, and the new
token is not saved. River Pilot finds where the file is only as the system does,
which is how it reads it back. Every write of `telemetry.toml` checks,
just before it replaces the file, that the file is still what it read,
where its link and its folder's link lead included: an edit you make
meanwhile, or a link a dotfile manager points elsewhere, is never written
over, and the change starts again from it, as it does where it sees
something moved under the write itself. A write that fails at any step
while nothing about the file changed is the path refusing it, and takes no
write: an off there is held in memory, as above. Every write records usage
analytics as River Pilot last recorded them, never an older answer a restored
file holds, and an off is read back once written and written again until
it reads. These checks are for hand edits and dotfile managers changing
the file as River Pilot writes it, not for a program set on undoing your choice.
One consequence follows: an off held in memory for a link to nothing is
lost if River Pilot restarts before the link leads somewhere, so if the file it
leads to then appears holding an older on, that on applies after the
restart, as any file someone else changed does. While River Pilot runs, it
writes the off there as soon as the file reads. A window older than its
host's daemon, whose on carries no version, cannot turn usage analytics on
there until it is updated, and a window cannot turn them on through a
daemon too old to refuse a stale on; turning off works either way.

Turning them off waits on nothing, and goes in this order. The window
where you turn them off stops at once, in memory, until the app answers
it: nothing waiting is handed over. A change of token, and a **Full
reset**, stop it the same way until they are answered; one whose request
never reached the app keeps it stopped until a choice made after it is
answered. The app takes
the off in memory the moment it arrives, under the lock that hands events
over, so no event of any window goes to that daemon from then on, and
tells every window, which stops. Then it keeps the off: it writes its
record of it, syncs it to the disk, and reads it back. Only then does it ask
the daemon you chose it for, if its link reaches that daemon now. An off
chosen in a window that did not yet know its daemon is the daemon's the app
is bound to, asked of it at once; where none is, it is the first daemon's
that answers, and holds every host until then.
The off is saved where its record is on disk, or that daemon's answer says
`telemetry.toml` holds it; where neither is, Settings says it was not
saved, and it holds while River Pilot runs.

An off goes only to the daemon you chose it for: one chosen while the app
is linked to another daemon, or to none, is kept for that daemon and asked
of it whenever the link reaches it, and changes nothing of any other. That
daemon's answer says `telemetry.toml` holds the off only where the file
holds what it holds, read and compared (`usageSaved`). Each daemon holds
its own choice: a daemon whose settings are new starts off,
unless the settings it is given say on. An off chosen before any daemon
answered is the first daemon's that answers.

The record is one small file per daemon host in the app's data folder
(`usage-off/`). It names the daemon host (a random id) and holds the
version the off was chosen against, and the off's place in the order offs
were chosen in: no event. It is written to a new file, synced, renamed over
the record, and the folder synced; where no new file can be made there, it
is written over the record already there, in place, and synced. A record
removed has its folder synced too. While it stands, the app
hands that host no event, also after a restart, and Settings says the
change was not saved. Each time the app's link reaches that daemon, and
before an on you choose for it, the app asks it for the off again. Only
that daemon's answer that `telemetry.toml` holds that off, or one chosen
after it (`usageSaved`), removes the record: an off it holds in memory
only, where it cannot write `telemetry.toml`, is lost to its restart, so
the record stays; no answer to an on removes it, nor any answer to a
request made before the off was chosen. An on you choose while it stands
goes only once that daemon has saved the off, and only if you chose it
after that off. A record that does not read, or a folder of them that does
not, holds every host until it reads, and no other host's answer removes
it: the daemon whose host it is named for takes it as its own off.
Settings says so ("Usage analytics are paused: a saved choice for one of
your computers can't be read"), and offers to discard a record that does
not read, asking first; nothing else discards one, and usage analytics
stay paused until you do, or it reads again. It discards only a record it
read that holds no off; one it cannot open or remove is left, and Settings
says it could not. The app reads a record only where it is a regular file,
and opens it without waiting: anything else put there, such as a pipe, a
device or a socket, never holds the app up and does not read. Settings
never discards one; one at the record name of one of your computers is
written over as that computer's off when its daemon connects, or when you
turn usage analytics off for it. A folder that does not read is said too,
and left as it is. An off
chosen before any daemon answered holds every host until the host that
answers first has a record of it on disk that reads back. Deleting local
history and a full reset both keep the record, which holds none of your
history: one for another host is still asked of that host. A full reset
records this host's own off, and gives it a new id, which its old record
no longer names; while it runs, the app hands nothing over. A window of an
earlier River Pilot kept such a record in its own storage instead; a window of
this one carries it to the app as it starts, before it hands anything
over, and lets it go only once the app has kept it on disk and read it
back; one that does not read, or whose version is not one the app takes, is
carried as an off of no version.

No disk work runs under the lock that hands events over, which the link
reads as it writes each call: every record's write, read back and removal,
and every read of their folder, runs in the app's one writer, one at a
time, off the thread that draws the windows. A change is decided in memory
first, and the writer then writes the latest the app holds for that host,
so a later off is never overwritten by an earlier one. A slow disk delays
the answer to the change that waits on it, never the link, a window, or an
off taking hold. Until the records are read as the app starts, nothing is
reported.

Turned on, or given another token, they start only once the app says so:
it reports only once the daemon's answer, as read on the link's
connection, says on. Turning them on, and saving a token, go only to the
daemon you chose them for, and only while the app's link reaches it: they
never wait for the link, so neither reaches a daemon the app reaches
later. A change of token stops reporting until its answer, and one the
daemon could not save until a choice that reached the app after it is
answered. Without a version
they are off: `usage = true` written into `telemetry.toml` by hand sends
nothing until you turn them on in a window.

| Event                     | Fields                                                                                                                                        |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| `app_opened`              | nothing more                                                                                                                                  |
| `command_run`             | `command`, a shortcut action from `src/keybindings.json`, or `choose_theme`, `choose_mode` or `resume_all`; `via`: `key`, `menu` or `palette` |
| `palette_picked`          | `kind`: `command`, `thread`, `setting` or `file`                                                                                              |
| `view_opened`             | `pane`: `main`, `workspace` or `settings`; `view`, the kind of page or tab, such as `inbox`, `memory` or `file`                               |
| `button_clicked`          | `button`, a name from `src/usageButtons.ts`                                                                                                   |
| `thread_menu_action`      | `action`, the item's id in `THREAD_MENU`; `via`: `menu_bar` or `popup`                                                                        |
| `completion_picked`       | `kind`: `skill`, `file` or `thread`, the kind of message-box completion picked                                                                |
| `link_opened`             | `kind`: `pr`, `thread`, `file` or `web`, the kind of link clicked in a chat message                                                           |
| `draft_suggestion_result` | `outcome`: `preview`, `none` or `timeout`; `latency`: `under_500ms`, `500ms_to_2s`, `2s_to_5s` or `5s_plus`. Never the suggestion's text      |
| `draft_suggestion_action` | `action`: `accept`, when you took a Tab suggestion (older builds also sent `dismiss`). Never its text                                         |

Each button counts from its own click handler, and each shortcut, menu
item or palette command where the app runs it: one the app turns down,
as behind an open dialog or for a thread that is running, or one an
editor or another control takes for itself, does not count. A link in a
chat message counts as `link_opened`, by its kind; a thread link there is
not also the `thread_reference` button, and links elsewhere count nothing
new. The Simulator pane's buttons count by name only (`simulator_boot`,
`simulator_home`, `simulator_lock`, `simulator_rotate`, `simulator_screenshot`,
`simulator_display`,
`simulator_shutdown` (Off), `simulator_allow_agent`, `simulator_toggle_agent`,
`simulator_toggle_isolation`, `simulator_share_device`, `simulator_release_owner`,
`simulator_take_over`, `simulator_open_owner_thread`, `simulator_side_by_side_toggle`,
`simulator_switch_thread_device`, `simulator_all_running_toggle`,
`simulator_watch_running`, and the thread list's `sidebar_thread_simulator`,
on a foldable `simulator_fold_menu`, `simulator_fold_closed`,
`simulator_fold_half` and `simulator_fold_open`, and on an Android emulator
`simulator_back`), never which device or thread they were for, nor the angle
or consent state chosen. Dismissing the status bar's notice, which never shows
an error, counts as `status_notice_dismiss`; builds before December 2026
sent it as `error_dismiss`.

The daemon adds to each event: its time, a random id for it
(`$insert_id`, kept through every retry, so Mixpanel keeps it once), the
install's id, and the operating system of the app that handed it over.
Nothing else: the browser's name and version, the screen size and a
library's version are not sent, and the requests come from the daemon's
host.

The install's id is the daemon's alone: it makes one (`usageInstall` in
`telemetry.toml`) and never tells a window. A new one each time you turn
usage analytics on, even where they were on already as the daemon knows
them, each time their token changes, and each time **Delete all local
history** or **Full reset** is taken, which raise the version with it;
none while they are off. Both write it only inside River Pilot's settings
folder, through their own replacement: a `telemetry.toml` there that links
elsewhere is replaced, never written through, and nothing else in the
folder is written while they do. So an id lasts only while usage analytics
stay on, and turning them on again starts a new one.

A window hands its events to its app when it is idle, tagged with the
number of the app's state it showed. The app takes them only where that
is its state still and it reports, gives each the version of what the
daemon holds as read on the link's connection, and hands them only to that
daemon, on that connection (`usage_events`), reading what holds them again
as they are written: a window that has not yet heard a change hands over
events the app drops, so nothing passes the app. The daemon takes each
only where usage analytics are on at that very version, under a project,
and the event is one of the names and fields below
(`src/usageAllowlist.json`, which the window's own lists are checked
against). A daemon that does not take them is handed nothing. Events made
while the daemon link is down are not sent: the app refuses them at once
and the window drops them, so none waits for the link to come back. A
call the app asks only of one daemon (an event, a change of usage
analytics, a read of their state) that the connection drops before its
answer ends as not sent, and is never sent on another connection.
The daemon applies a change of usage analytics before anything else a
change of its settings does: other settings work that fails never leaves
it sending under the state it replaced. When it reads its settings again,
it reads `telemetry.toml` first and applies what it holds on its own, so an
off written there outside River Pilot is taken, and its sender stopped, though
the rest of the settings does not load (a `config.toml` that does not read,
a default working folder that is gone); a `telemetry.toml` that does not
read at all stops the sender.
The daemon keeps what it takes in memory only, never on disk, for the one
state of usage analytics it took it under: an off, a reset, a new install
id or another project drops everything waiting and ends a request under
way. It holds at most 10,000 events, dropping the oldest; sends them 10
seconds after the first one waits, in requests of at most 2,000 events or
10 MB, and nothing while none waits; drops any older than five days, which
Mixpanel would refuse; gives a request 10 seconds; sends one again after a
network error, a timeout or an answer that Mixpanel is busy, waiting from 2
seconds, doubling up to five minutes, at random within that, or as long as
Mixpanel asks; and drops one Mixpanel refuses as malformed, saying so once.
A daemon that stops loses what waited.

Every name is a fixed one from River Pilot's source. Never sent: thread titles,
warp names, file names and paths, skill names, link addresses, message
text, what you type or search for, and which thread, file, link or theme an
event was about. The app does not record the screen or capture clicks on
its own, it does not send your login, and Mixpanel is told not to derive a
location from the daemon host's address.

## Delete all local history

**Delete all local history…**, under **Settings → Privacy → Delete**,
deletes from this computer only: every thread and its transcript, the
search index, captured tool output, attachments, composer drafts, Daily,
memory, the simulator tool's screenshots, the copies of the store River Pilot
set aside (when restoring a snapshot or moving the Mac app's old store,
and that old store's own copy), and River Pilot's archive files (each thread's
directory and each document's Markdown export in the archive folder; the
folder's other files stay).
Settings, providers, sign-ins, phone pairings, this
host's id, the model references providers last listed
(`model-listing.json`, see below) and the window's look and preferences
stay, and so do the app's records of an off of usage analytics the daemon
has not recorded yet (`usage-off/`, see [What usage analytics
send](#what-usage-analytics-send)). A confirmation says what goes and what
stays. It also says what linked hosts do: their own threads are not
deleted, and this computer's copies of them come back at the next link,
while they drop their copies of this computer's threads the next time they
link. And it says that a synced archive folder syncs the deletion
everywhere.

The window records the request and stops saving drafts. The daemon writes
`delete-local-history.json` in its data directory and answers. Then it stops
the way SIGTERM stops it: running threads stop, and every process their
tools, host tools and worktree setups started ends. It exits with status 75
for whatever runs it (launchd, systemd or `river-pilot-daemon start`) to start it
again. When nothing does, as for a daemon run in a terminal, the window
starts one, as it does at launch. The next start, before it opens the
store, builds the new one beside it, with what is kept copied in and
checked. If that fails, the old store stays live and nothing is deleted.
Only then does it set the old data aside, all of it or none, put the new
store in its place, and delete the old. No store ever serves without what is
kept. A start that stops part way, or cannot delete something, finishes at a
later start and never touches anything written since.

The daemon's record of the deletion is the only word on it. At every launch,
while the backend starts and before any of the app runs, the window follows
it in one loop. Each turn it reads the record: from the daemon while one
answers, otherwise from the data directory, and then it starts a daemon too.
It shows what the record says and nothing else. While a deletion is under way
it says so. Once the new store serves, it clears its own drafts and storage,
once per deletion. A failure shows its error with Try again, which only asks
the daemon to go on, and Open River Pilot; every start of the daemon tries again
anyway. A
request whose answer was lost is never sent again blindly: the window reads
the record, and only when there is none does it offer to ask again. There is
only ever one deletion: asking while one is not done shows that one, with
Try again if it failed. A daemon that cannot start, or stops on an error
before the deletion finishes, leaves its failure in the record too, which
the window reads from the data directory.
The window follows only the daemon it links to, at that daemon's socket and
data directory, which the record names: a source build attached to the
installed daemon follows the installed daemon's deletion, and one on its own
daemon its own. Nothing is asked unless the daemon the window links to keeps
its data where the one it follows does.
Only the user at this computer can ask: not a phone, a linked host or an
agent.

## Full reset

**Full reset…**, beside it, deletes everything River Pilot keeps on this
computer. That is all the history above, and with it what River Pilot writes in
its settings directory (the settings files, global instructions in
`AGENTS.md`, themes, providers, Privacy choices; anything else there, a
`.git` say, stays), every phone pairing, the connection key and the
phones' TLS key, every
sign-in, web search's key, and the model references
providers last listed. The old Mac app's own sign-ins stay with it. The
reset is recorded first. Then River Pilot revokes every sign-in
that can be revoked, at its server, as signing out does, and only then
starts again. A reset whose revocation did not finish deletes nothing
until Try again revokes them. The next start builds the new store with
nothing kept and a new host id, so linked hosts and phones see a new
computer and every phone pairs again. Once that store serves, the
sign-ins, tokens, keys and settings are removed, the settings last;
`telemetry.toml` is left holding only usage analytics' next version, so it
never goes back, with usage analytics off. It then starts once more on
default settings, for a first run. The window clears all of its own
storage too, how it looks included. The app's records of an off of usage
analytics the daemon has not recorded yet (`usage-off/`) are kept, as
[What usage analytics send](#what-usage-analytics-send) explains. A full
reset is the same one deletion record as above, followed the same way:
asking while a deletion is unfinished follows that one. A full reset's
record is a file of its own (`full-reset.json`), and a daemon from before
full resets refuses the request, so the window says it is out of date
rather than deleting only history. A deletion of history that an older
River Pilot on the same store records beside a full reset waits on it: the full
reset deletes all that one would.

### The model references providers last listed

`model-listing.json`, in the data directory, keeps the model references
(`<provider>/<model>`) the last successful listing named, so that after a
start a new thread on one of them is created without waiting for every
provider to list its models again. It holds no history, no credential and
no address: each provider is named by its id and a hash of its id, wire
API and base URL, as a base URL can carry a key. It is private to you (mode 0600) and replaced whole. River Pilot ignores it when it is missing, unreadable,
readable by others, corrupt or of another format, and then lists as it
always did. Deleting local history keeps it; a full reset removes it.

### How a deletion touches the disk

Every change either deletion, or the rollback of one, makes on disk (each
removal, rename, new folder and copy) goes through one module
(`reset_fs`), and clippy refuses any other in the modules they run. It
resolves each folder it changes once, refuses `/` and the home directory,
treats a link as a link without following it, and changes only what lies
in the folder it resolved. The one exception: when a full reset is asked
for and River Pilot's settings folder is missing, it is made as it is named,
before it is resolved and checked. That only ever adds empty folders,
never removes or replaces anything.
