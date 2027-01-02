# Privacy

River Pilot runs on your machines and keeps your threads there. The
configured [desktop](#usage-analytics-in-the-desktop-app), [iPhone](#usage-analytics-in-the-iphone-app)
and [Android](#usage-analytics-on-android) apps report which pages and actions
are used, never your work. The daemon reports nothing. Beyond that, out of the box it
sends nothing anywhere except what your model providers need to answer, the
update checks described below, and, during first-run setup, one question
about a hosted account's launch offer ([Launch offers at
setup](#launch-offers-at-setup)). This page lists every flow that takes data
off the machine, and how to delete what River Pilot keeps.

## What leaves your machine

On desktop, **Settings → Privacy** gathers every flow that takes data off the
machine. Its usage analytics switch controls this desktop installation only.
Everything else is listed with a link to its
own settings: model providers (each thread's messages, shared files and
tool output go to its model's provider, which River Pilot also asks for its
model list and checks answers; a provider you sign in to may also offer data
sharing of its own, which shows under "Shared with providers" in its own
words, off until you turn it on: [Data sharing a provider
offers](providers.md#data-sharing-a-provider-offers); once a thread uses a paid
turn or a model that does not allow trace sharing, River Pilot asks the provider
not to store that thread's future turns, and a provider may report your
account's percentage-only usage limits when you are signed in: [Usage limits
a provider reports](providers.md#usage-limits-a-provider-reports), and may give
the account an invite to share: [Invites](#invites)), web search (hosted search sends nothing
beyond what the provider already receives; with a Serper key, search queries
go to Serper; without one, threads on your River Pilot plan's models send theirs
to the plan's service, which passes them to its search provider: [Search with
your River Pilot plan](web-search.md#search-with-your-river-pilot-plan)), memory,
linked hosts (direct SSH by
default; optional Iroh routing is off until enabled, see [Host links over
Iroh](#host-links-over-iroh)), phones (off
until you let them connect; see [Phones](#phones)), and the archive folder,
plus GitHub through your own `gh` (listed alongside them). Under "Data on this machine" it also says
what River Pilot keeps locally, including, for phones, the keys they check this
computer by and, for each paired phone, its public key and the id made from
it, its name and platform, the model, system and app version it reports,
how and from what address it last connected, the public address it reports
for itself, and when it paired and was last active.

A server has no Settings window. There,
`river-pilot-daemon sign-in sharing <account> on` shows what a provider you sign
in to asks to share, in its own words, and lets you choose. Use `off` instead of
`on` to turn sharing off.

The [OpenRouter preset](providers.md#openrouter) includes River Pilot’s name,
public repository URL and app categories on requests to OpenRouter so it can
count them in its public app rankings. These headers identify the app, not you
or your work. They add no separate request and don’t go to custom servers.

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

## Shared links

**Share** sends one brief, plan or file to the place you choose, such as a
GitHub gist. It happens only when you ask, or when you allow an agent's request.
With **Live sync** on, later edits are sent too. Documents of private and
restricted threads are never sent.

**Images.** The Share box shows every image from your computers that a link can
hold, and uploads only the ones that stay ticked. Images in the document's project
start ticked, and so do those you attached in its thread. Images from elsewhere in
your home folder or a temporary folder start unticked, with their folder named.
River Pilot never uploads:

- a file that is not a PNG, JPEG, GIF or WebP image by its content, whatever its
  name says, or one the box cannot show you whole, such as a moving image;
- an image attached in another thread;
- anything in a hidden or protected folder, such as keys and settings, in
  River Pilot's own data, or in a private thread's folder. Where a link on the
  disk really leads is what counts, and for a copy River Pilot kept, where the
  original was. A copy of an image an agent looked at is never uploaded.

When you share from a linked computer, images from outside the project are offered
only if the document's thread already showed them there.

Location, camera, author and other hidden data are removed first, and the image gets
a new name. You approve what an image shows, not its file name: if a later edit adds
or changes one, or one you took out comes back, a live link waits until you have
looked at it. What you approved for a few people is asked about again before more
people can open the link. An agent cannot add images to a link. Only GitHub gists
hold images today. In every other link, and for an image that is left out, a reader
sees its description.

A gist keeps its earlier versions, so anyone with the link can still open an image you
took out, until you revoke the link. Revoking deletes the gist and its images. GitHub
can keep showing an image by its own address for about five minutes after that.

**Links to files.** In a brief, a plan or a Markdown file, a link to one of your files
becomes its words. Other formats, such as HTML, are sent as they are, without your
images.

**Places on your computers.** Before anything is sent, River Pilot reads the exact
text and title and looks for paths that say something about you or your
computers. The Share box lists each one, and nothing is sent until you confirm.
An agent cannot confirm a new one for you: its request is refused before you are
asked. If a later edit to a live link names a new one, that edit waits until you
confirm it. The computer that holds the document checks this, whichever computer
you share from.

| Listed | Not listed |
| --- | --- |
| A home folder: `/home/ann/notes`, `/Users/ann`, `C:\Users\ann`, `~/notes` | A folder every computer has: `/etc/fstab`, `/usr/bin/git`, `/opt/tool`, `C:\Windows` |
| Your user name, or the name of this computer or a linked one: `/srv/ann/x`, `build-mac:/etc/hosts` | The same folders without a name: `/srv/x`, `/var/log/syslog` |
| A disk or a shared folder: `/Volumes/Backup/x`, `/mnt/data`, `D:\work`, `\\server\share` | A web address: `https://example.com/home/ann` |
| A `file:` address: `file:///etc/hosts` | `file://` as a word |

This finds paths left in by accident. It does not look for one that someone hid
on purpose, for example inside a script.

If you go back to a version of River Pilot from before this check, links you made
stay as they are, and an edit that was waiting is not sent. The next edit to a
document with **Live sync** on is then sent as it is, with its paths.

**Public links.** When you sign in to a hosted plan that declares public sharing
(such as the River Pilot plan), **Share** can offer a **Public link**, which
anyone can open. It is off by default, and hidden until the plan's service
enables it for your account and region (United States only). Opening **Share**
asks the plan's service, with your sign-in, whether public links are available
for your account, and asks again if a sign-in or your sharing providers change
while it is open. River Pilot also asks when you review and create a public link,
and when an agent asks to create one. After you create one, it asks for that
link's status while the link is checked or under review, when you open **Share**
on that item, and when you choose **Check status**. If you are not signed in to
such a plan, nothing is asked. No artifact, file name, or thread content is sent
until you explicitly confirm each public link—or explicitly approve an agent's
`share_artifact` request, which is never granted for a thread and is bound to
the exact bytes, title, account, and settings shown. Each public link shares one
version only: later edits are not included, and **Live sync** is not available.

When you create a public link, River Pilot uploads the exact artifact bytes
(within the formats and size limit the plan's service advertises—text, Markdown,
briefs, plans, images, PDFs, HTML/SVG, and short audio or video; archives,
executables, private or restricted threads, protected directories, and files
referencing withheld threads are always refused), along with its title, file
name, media type, and SHA-256 digest, to the plan's sharing service (declared in
the sign-in preset's `[publicShares]` block) for automated safety scanning and
re-encoding. No public link is shown until the service confirms the snapshot
passed checks; once approved, the re-encoded snapshot is hosted publicly without
sign-in on the preset's separate public viewer origin (`view.riverusercontent.com`
for the River Pilot plan, United States only). Revoking a public link asks the
service to remove public access and delete the hosted copy (unless preserved
under a legal or safety hold), though copies someone already saved cannot be
recalled. Marking a thread private or restricted, trashing or deleting the
artifact or thread, or deleting local history automatically queues revocation
for pending and active public links.

## Phones

Phones are off until you choose **Pair a phone**, and again once no phone is
paired. While they are off, River Pilot runs nothing for them and contacts no relay or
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
port mapping is off by default; if you turn it on (Settings → Phones →
Advanced → Router port mapping, or `portMapping = true`) while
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

## Usage analytics in the iPhone app

The iPhone app reports which of its pages you open and which actions you
take, so the ones nobody uses can be improved or removed. This is always on
in the published app: there is no setting for it, and the app shows nothing
about it. A build that names no Mixpanel project
(`RIVER_PILOT_MIXPANEL_TOKEN`, see [Build-time
settings](releasing.md#build-time-settings)), as one you build yourself is
unless you set it, makes no event and has no install id, and the sample
computer never reports.

## Usage analytics on Android

Signed, versioned Android releases use the same `RIVER_PILOT_MIXPANEL_TOKEN`
as iPhone and desktop. Reporting starts when the app reaches the screen,
not during a background-only refresh. Like iPhone, there is no prompt or
switch. Debug, Lab, unsigned and unconfigured builds never create a usage
ID, queue events or send them. Android keeps the random installation ID
in private storage excluded from backups. Clearing app data resets it. The
Android sample computer never reports analytics; its synthetic work stays on
the phone and uses no host or model-provider connection.

## Mobile usage events

Both mobile apps post events straight to Mixpanel's US servers
(`api.mixpanel.com`), to the project the build names, with no Mixpanel
library, no cookie and no advertising identifier. Each event carries:

- its name and the properties in the table below, which are names written
  in the app's source, flags and small counts;
- a random installation ID that links sessions on that installation.
  Android creates it on first delivery and iPhone on first launch;
- a random event ID, time, operating system (`$os`: `iOS` or `Android`),
  app version and the public project token. Separate installations have
  separate IDs, even when paired with the same computer.

No event carries a thread's title, a message, a file name or path, a
computer's name, an id of anything of yours, or anything you typed. The
request asks Mixpanel not to derive a location from your IP address
(`ip=0`), though Mixpanel's servers still see the address the request comes
from. Events wait in memory for a few seconds to go together; one that
cannot be sent is tried again while the app runs and is gone when it quits.

| Event | Sent when | Properties |
| --- | --- | --- |
| `app_opened` | The app is opened and reaches the screen. | none |
| `app_foregrounded` | The app comes back to the screen. | none |
| `view_opened` | A page is shown. | `pane`: `main` or `settings`. `view`: for `main`, `threads`, `thread`, `docs`, `plan`, `brief`, `prs`, `pr`, `search`, `needs`, `new_thread`, `pairing`; for `settings`, `home`, `appearance`, `notifications`, `storage`, `licenses`. |
| `message_sent` | You send a message to a thread. | `attachments`: how many, up to 10. `after_turn`: whether it waits for the turn to end. |
| `thread_started` | You start a thread. | `queued`: whether its computer was away. |
| `question_answered` | You answer a question. | none |
| `approval_answered` | You allow or decline an approval. | `allow`: which. |
| `dictation_started` | You start dictating. | none |
| `computer_paired` | A computer is paired. | `automatic`: whether the app made a direct connection by itself. |
| `thread_menu_action` | You act on a thread. | `action`: `retire`, `move_backlog`, `move_active`, `stop`, `kill` or `rename`. |
| `link_opened` | You open a link in a message. | `kind`: `thread`, `plan`, `brief`, `pr`, `web` or `file`. |
| `theme_changed` | You change the app's look. | `setting`: `mode`, `palette` or `pure_black`, never what you chose. |

To stop the reports, delete the app or block `api.mixpanel.com`: the app
works the same without them. Uninstalling deletes the installation ID,
not events already received by Mixpanel. Those events are subject to the
publisher’s project retention settings.

## Usage analytics in the desktop app

The published desktop app reports which of its pages you open, which
commands and actions you use, and which built-in providers' models you send
messages to, so the ones nobody uses can be improved or
removed. The card shown at first launch asks, with **Share usage analytics**
already checked, and nothing is sent until you answer it. After that it is on
until you turn it off: **Settings → Privacy → Share usage analytics**.
If River Pilot cannot save your choice, or cannot read the one it saved, it
reports nothing until it can.
Clearing the box on the card or turning the setting off stops the reports,
drops any still waiting, and deletes the install id; turning it on again
makes a new one. A build that names no Mixpanel project
(`RIVER_PILOT_MIXPANEL_TOKEN`, see [Build-time
settings](releasing.md#build-time-settings)), as one you build yourself is
unless you set it, makes no event, has no install id and shows no switch.
The daemon never reports, on this computer or on a linked host.

The app's own process posts events to Mixpanel's US servers
(`api.mixpanel.com`), to the project the build names, with no Mixpanel
library. The window still loads nothing from the internet: it hands the app
a page or command name, and the app accepts only names on its list
(`apps/desktop/src/usageAllowlist.json`). Each event carries:

- its name and the properties in the table below, which are names written
  in the app's source, flags and small counts, and for `model_used` a public
  provider and model name;
- a random install id, kept in `usage.json` in River Pilot's data directory
  until you turn usage analytics off or do a full reset, which starts over
  as a first launch: a new id, the card to answer again, and any event still
  waiting dropped. River Pilot follows the reset's own record, so a reset
  it could not finish at the time is finished at the next launch, and
  nothing is sent until that record has been read. Both are read again
  before each batch, so a reset or the switch turned off in another running
  copy of the app that shares them stops this one too;
- the time, the operating system's family (`Mac OS X`, `Windows` or `Linux`)
  and the app's version.

No event carries a thread's title, a message, a file name or path, a host's
name, an id of anything of yours, or anything you typed. A provider or model
is named only in `model_used`, and only where the name is public: a built-in
hosted provider's id, and a model name only if it is one of the names this
version of River Pilot was built with. A provider you added by its address,
a local server, a fine-tune, a model under an account of your own and any
model this version does not know by name are all sent as `other`. The
request asks Mixpanel not to derive a location from your IP address
(`ip=0`), though Mixpanel's servers still see the address the request comes
from. Events wait in memory for a few seconds to go together; one that
cannot be sent is tried again while the app runs and is gone when it quits.

| Event | Sent when | Properties |
| --- | --- | --- |
| `app_opened` | The app starts. | none |
| `app_foregrounded` | The window comes back to the front after a minute or more behind another app. | none |
| `view_opened` | A page is shown. | `pane`: `main`, `workspace` or `settings`. `view`: for `main`, `inbox`, `prs` or `history`; for `workspace`, the kind of tab (`work`, `changes`, `thread-prs`, `thread-answers`, `plans`, `briefs`, `instructions`, `scratchpad`, `daily`, `needs`, `analytics`, `simulator`, `browser`, `memory`, `plan`, `new-plan`, `external`, `image`, `pdf`, `file`, `reader`), never which file or plan; for `settings`, the page (`general`, `appearance`, `agent`, `endpoints`, `hosts`, `phones`, `sharing`, `privacy`, `keys`, `about`). |
| `command_run` | A command runs: by its shortcut, or chosen from a menu or the command palette. A press or a choice that changes nothing, such as opening a page that already shows, is not reported. | `command`: its name in `keybindings.json`, such as `new_thread` or `toggle_sidebar`; commands that type (send, a new line, indenting the daily note) are not reported. `via`: `key`, or `menu` for a menu or the palette. |
| `palette_picked` | A row of the command palette is run. | `kind`: `command`, `thread`, `setting` or `file`, never which. |
| `message_sent` | You send a message to a thread. | `attachments`: how many. `delivery`: `queue`, `queue_after_turn`, `steer` or `now`. |
| `thread_started` | You start a thread. | none |
| `question_answered` | You answer a question. | none |
| `approval_answered` | You allow or decline an approval. | `allow`: which. |
| `setup_step_shown` | A step of first-run setup comes on screen. | `step`: `folder`, `appearance`, `connect` or `first_thread`. |
| `setup_connect_chosen` | You answer setup's Connect step. | `choice`: `sign_in` or `own_provider`, never which. |
| `setup_finished` | First-run setup ends. | `how`: `first_thread`, `import` or `later`. |
| `sign_in` | A sign-in to an account is started, cancelled or finished with a code, or you sign out. | `step`: `started`, `code_started`, `code_finished`, `cancelled` or `signed_out`, never which account. |
| `provider_added` | You add a provider. | `kind`: how it connects (`key`, `sign-in`, `local` or `custom`), never which. |
| `sessions_imported` | You bring sessions over from another tool. | `imported` and `failed`: how many. |
| `model_used` | You send a message from a thread's composer. | `provider`: the id of a built-in hosted provider (such as `openai` or `anthropic`), or `other` for a server of your own, a local one, a built-in provider you have pointed at another address, a thread that runs on another of your computers, or anything else. `model`: the model's name where it is one written into this version of River Pilot (the models its built-in providers recommend or are set up for), or `other` for every other model: a fine-tune, a model under an account of your own, one newer than this version, or any model of a provider reported as `other`. |
| `thread_action` | You act on a thread. | `action`: `rename`, `stop`, `stop_all`, `resume`, `resume_all`, `kill`, `delete`, `fork`, `fork_to_host`, `retire`, `move_backlog`, `move_active`, `undo_move`, `persist`, `delegate`, `finish_delegation`, `make_independent`, `sleep`, `wake`, `restore`, `import` or `change_model`, never which thread or what it was renamed or changed to. |
| `thread_opened_from` | You open a thread from outside the window. | `from`: `notification` or `tray`. |
| `need_handled` | You settle a Needs-you item. | `action`: `dismiss`, `complete` or `restore`. |
| `plan_action` | You act on a plan. | `action`: `create`, `build`, `trash` or `restore`. |
| `pr_action` | You attach a pull request to a thread or detach one. | `action`: `attach` or `detach`. |
| `artifact_shared` | You share an artifact or change a share. | `action`: `create`, `update`, `live_sync` or `revoke`. |
| `memory_action` | You change a memory. | `action`: `approve`, `edit`, `invalidate`, `promote` or `purge`. |
| `search_result_opened` | You open a search result. | none |
| `suggestion_accepted` | You take the composer's suggested message. | none |
| `phone_action` | You pair or unpair a phone. | `action`: `pair`, `allow`, `deny`, `revoke` or `unpair_all`. |
| `host_action` | You add, remove or reconnect another computer, or install River Pilot on one. | `action`: `add`, `remove`, `reconnect` or `install`. |
| `update_action` | You ask the updater for something. | `action`: `check`, `install`, `channel` or `go_back`. |

What Mixpanel already received stays in the publisher's Mixpanel project
under an install id that nothing on your computer still holds once you turn
usage analytics off.

## Host links over Iroh

Host-to-host links over Iroh (`river-pilot/link/1`, and `river-pilot/ssh/1`
to an older River Pilot) are off by default.
Until you enable an outbound Iroh route (**Reach over Iroh** in Settings →
Hosts, or `river-pilot daemon hosts reach <host>`) or allow an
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
or in Settings → Phones). A relay and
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

Whenever a linked computer connects to this one while its Iroh endpoint runs,
this one says its own endpoint id and relays (never its addresses), so that the
other finds it again after they have changed. Nobody else is told.

## Update checks

**Check for updates automatically**, on by default and changed in Settings →
Privacy, lets an installed River Pilot read this project's GitHub
releases over HTTPS soon after it starts and about every 15 minutes, so GitHub
sees your IP address and app version (falling back to `GH_TOKEN`,
`GITHUB_TOKEN`, or your `gh` sign-in only when GitHub won't serve the release
without one, such as for a private repository or when its anonymous limit is
reached). Off (`automatic = false` in `updates.toml` beside `config.toml`),
neither the app nor its self-healing installer checks on its own; **Check for
updates** still does.

When you link or update a Linux computer from a Mac and this Mac does not
already have the matching River Pilot daemon cached (or provided through
`RIVER_PILOT_DAEMON_DIR`), River Pilot downloads the matching Linux daemon
archive and its signature over HTTPS from the same GitHub release as the app,
verifies the signature against the public key built into the app, and caches
the verified binary locally. The request carries no account, host, or usage
data—only the release build, target Linux architecture, and a standard
`User-Agent` (so GitHub sees only your IP address and those fields, using
`GH_TOKEN`, `GITHUB_TOKEN`, or your `gh` sign-in only when GitHub refuses an
anonymous download).

## Launch offers at setup

A hosted account the first-run setup offers may come with a launch offer
that its service can switch off after a build ships (`[offer] url` in its
preset). While setup is shown, the daemon asks that address once per window,
over HTTPS, whether the offer is on, and setup shows the offer only if the
answer says it is. The request carries nothing of yours: no account, key,
thread, or identifier. The service sees only your IP address and the
question. A build whose first-run offers name no such address asks
nothing, and nothing is asked once setup is done.

## Invites

A provider you sign in to may give your account an invite link ([Invites a
provider gives](providers.md#invites-a-provider-gives)). While you are signed
in, the daemon asks the provider's service for it over HTTPS with your
account's session, as it asks for your usage limits. The request carries
nothing else: no thread, message, file, or path. The link, the numbers and
the bonus stay in memory and are read again; none of it is written to disk.

**Your friend sees your name.** The link identifies your account to the
service, and the service's sign-in page shows the friend who opens it your
account's display name, as the person who invited them. Share the link only
with people you are content to show that name to.

**What the link records.** The link holds a code for your account and nothing
about the friend. When a friend opens it, the service keeps the code in a
cookie on its own site until they sign up, then records on their new account
that your invite brought them. River Pilot sets no cookie and reads none.

**What you see of your friends.** A count of how many joined and how many
signed up and have yet to count. River Pilot is never told who they are.

**What the service checks.** Before an invite counts, the service that runs
River Pilot's own plans checks that your friend has started using River Pilot,
by the total size of the prompts their account has sent, not what the prompts
say. It compares the network and IP address each of you signed up from, and
runs its usual check for abuse on your friend's account. Friends on the same
network, as at home or at work, may not qualify.

**A code you enter.** **Have an invite code?** takes a friend's code or the
link it came in. It sends the service only the code, with your account's
session.

Copying the link puts it on your clipboard and sends nothing. Hiding the
composer's chip is a preference kept in the window's own storage, which
[deleting local history](#delete-all-local-history) keeps.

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
