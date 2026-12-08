# Privacy

River Pilot runs on your machines, keeps your threads there, and sends no
telemetry or usage analytics. Out of the box it
sends nothing anywhere except what your model providers need to answer, the
update checks described below, and, during first-run setup, one question
about a hosted account's launch offer ([Launch offers at
setup](#launch-offers-at-setup)). This page lists every flow that takes data
off the machine, and how to delete what River Pilot keeps.

## What leaves your machine

**Settings → Privacy** gathers every flow that takes data off the
machine. River Pilot sends no telemetry or usage analytics. Everything else is listed with a link to its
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
files and its connection to the app.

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
linked hosts or sent anywhere else. Revoking a
phone deletes its row and everything about it.

## Host links over Iroh

Host-to-host links over Iroh (`river-pilot/link/1`, and `river-pilot/ssh/1`
to an older River Pilot) are off by default.
Until you enable an outbound Iroh route (**Reach over Iroh** in Settings →
Connections → Hosts, or `river-pilot daemon hosts reach <host>`) or allow an
inbound computer (`river-pilot daemon hosts allow <endpoint>`), River Pilot
starts no Iroh endpoint for host links and contacts no relay or lookup service.

When enabled, a link to a computer that grants this one native links travels
as two streams of one end-to-end encrypted Iroh QUIC connection straight
between the two daemons. Each computer proves its Iroh endpoint key, and a
daemon takes a native link only from a peer daemon you granted one (over SSH,
by **Reach over Iroh** or `hosts allow --native`): that grant lets it link to
your daemon without SSH authentication, until you revoke it. Otherwise, and to
an older computer, Iroh is only the network path to its local SSH server
(`127.0.0.1:22`, or `sshPort` in `iroh-hosts.toml`): SSH still checks host keys
against your `known_hosts` and authenticates with your own SSH keys, and the
SSH stream travels inside the encrypted Iroh QUIC connection.
Direct-SSH fallback is enabled by default (`fallbackSsh = true`): if Iroh fails
before the link becomes ready, River Pilot falls back to direct SSH
automatically without bypassing SSH host-key or authentication failures.

Host links share the daemon's Iroh endpoint and relay and lookup settings with
[Phones](#phones) (`connections.toml`). Computers connect directly when they
can; otherwise their traffic goes through a relay (n0.computer's public relays
by default, your own `iroh-relay`, or none, as configured in `connections.toml`,
or in Settings → Connections → Phones when phones are allowed). A relay and
anyone on the path see the same metadata as for phones — both computers' IP
addresses and endpoint ids, connection timing, and packet sizes — never the
link's or SSH stream's content. With lookup on, a computer with allowed inbound
computers or outbound Iroh routes publishes which relay it is on, never its IP
addresses.

Allowed computers, their native grants and outbound Iroh routes stay on this
computer in `iroh-hosts.toml` and `iroh-links.toml` beside `hosts.toml`; they are never replicated to linked
hosts or sent anywhere else. Revoking an allowed computer removes its
entry and closes its live `river-pilot/link/1` and `river-pilot/ssh/1`
connections immediately, and
**Full reset** removes `iroh-hosts.toml` and `iroh-links.toml`.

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
stay. A confirmation says what goes and what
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
sign-ins, tokens, keys and settings are removed, the settings last. It then starts once more on
default settings, for a first run. The window clears all of its own
storage too, how it looks included. A full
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
