# Updates

An installed River Pilot keeps itself up to date from this repository's GitHub
releases. It checks in the background, downloads and verifies a new build
in its private staging directory, and installs it when you click **Restart**, or on its
own while River Pilot is closed. A build that fails to start is rolled back.

## Update channels

There are two channels:

- **Release**, the default: the latest release, which changes only when a
  release is published.
- **Main**: a build of every change merged to `main`, published as it lands.

Choose **Release** or **Main** under **Update channel** in the update dialog.
`install.sh` installs the release channel's build, or the main channel's with
`RIVER_PILOT_CHANNEL=main`. [Releasing River Pilot](releasing.md) says how each channel is
published.

## How a build is staged

`river-pilot-installer` (`crates/installer/`) owns installing, updating, and repairing River Pilot.
It ships in every bundle at `Contents/MacOS/river-pilot-installer`. Two copies run:

- The bundled copy. The app runs `river-pilot-installer stage` 20 seconds after
  launch, 30 seconds after the Mac wakes, every 15 to 18 minutes, and on
  **Check for updates**. Each failure in a row doubles the interval, up to 4
  hours. A check is one small direct HTTPS read of the channel's pointer
  release; the manifest and archive download directly from GitHub's release CDN
  only when the pointer names a build that is not staged. It downloads directly
  over HTTPS (falling back to `GH_TOKEN`, `GITHUB_TOKEN`, or `gh` only when
  GitHub won't serve the release without authentication), verifies the
  minisign signature and the Developer ID signature, and extracts the build
  into the installer's private staging directory
  (`~/.local/state/river-pilot/installer-ai.river.pilot/staging/<slot>/River Pilot.app` on
  macOS, `~/.local/state/river-pilot/desktop-installer/staging/<slot>/River Pilot` on
  Linux) when it shares a filesystem with the app, falling back to a hidden
  sibling `.<app>.update/River Pilot.app` if the app lives on another volume. Any
  stale legacy `<app>.update` directory left by older installers is removed
  once no rollback or staged build depends on it.
- `~/.local/bin/river-pilot-installer-ai.river.pilot`, run by the LaunchAgent
  `ai.river.pilot.installer` at login and hourly as `river-pilot-installer heal`.
  It finishes or rolls back an interrupted update. It reinstalls a missing or
  damaged app and installs new builds while River Pilot is closed. A bundled copy
  replaces it only after that copy completes a channel check.

A check stages the channel's build only when it is newer than the installed
one, without hitting GitHub's `/compare` API on routine updates:

1. Identical `BuildId` or commit prefix: `Same` (nothing to install; 0 API calls).
2. Different `YYMMDD` build dates (derived from UTC commit time and verified
   inside every signed bundle): ordered directly by date (0 API calls).
3. Same `YYMMDD` build date when both builds carry a monotonic UTC Unix epoch
   `RiverPilotBuildTimestamp` / `build_timestamp` (enforced monotonic by
   `scripts/build-metadata.py` and the publication gates, and cross-checked
   against the minisign-verified archive before staging so unsigned release
   metadata cannot forge a downgrade): ordered by timestamp (0 API calls).
4. Same `YYMMDD` build date with missing or tied timestamps (legacy builds from
   before `RiverPilotBuildTimestamp`): falls back to
   `https://api.github.com/repos/riverai-org/river-pilot/compare/<installed>...<channel>`,
   with the eight hex digits after the dash in each build ID. `ahead` stages
   the build; `behind` keeps the installed one; `identical` installs nothing
   again; `diverged` (including HTTP 404 "No common ancestor" across squashed
   histories) upgrades only when moving from an untimestamped legacy build to a
   timestamped build, and otherwise treats ambiguous same-day divergence as
   `Older` (requiring explicit "Go back" confirmation). A comparison that fails
   fails the check, which the status bar's update control shows, and stages
   nothing.

So someone on the release channel who installs a newer main build from a DMG
stays on it: heal and the window's checks record the channel's build as
`behind` in the state, and move once the channel has a newer build.
Going back is the user's own choice. After a check finds the channel's
build older, **Check for updates** says so and offers **Go back to
<build>…**. Only its confirmation, "This goes back to <build>…", records
the choice in the installer's state (`go_back`: that build, its channel,
and the build installed when the user confirmed) and stages the build (`river-pilot-installer stage --back <build>`, refused once the
channel publishes another). The status bar then says **Go back**, and the
dialog offers **Stay on this build**, which cancels it. It installs only on **Restart**;
heal leaves it staged. The installer itself holds the line: every path
that installs a staged build (heal, **Restart** through `river-pilot-installer
apply`, `river-pilot-installer install`) refuses one that no check found newer
than, or the same code as, exactly the installed build (`over` in the
staged record), unless `go_back` names exactly it, on the channel
selected now, over exactly the build installed now: the gate checks the
confirmation against the state when it installs, so however the state
changed since, a confirmation that no longer matches installs nothing. An app whose build ID cannot be read is judged by the build
the state recorded installing there, and fails closed with neither. The
record is spent once that build is in place, and void once the user
cancels it, switches channel, another build is installed, a check finds
the channel publishing another build (even if the rest of that check
fails), or a newer build is staged. A check also judges again whatever it
read before downloading: a build installed, or a channel switched,
meanwhile stages nothing, and an unlaunched update gives way to a newer
build only when that build is newer than the one the update replaced too;
a rollback restores exactly the recorded previous build and vouches for
nothing else. Repairing a damaged app and installing by hand never put an
older build in place either; they name the go-back instead.

## The update control

River Pilot has one update control, at the right of the status bar beside the
update channel (`apps/desktop/src/StatusUpdate.tsx`). These are
the app's own builds: an attached daemon's build does not change it.

The moment a build is staged, on a Mac or the Linux desktop, it says
**Update client** with an up arrow (**Go back**, with a down arrow, for an
older build the user confirmed going back to) until the app restarts into
it. Its tooltip names the installed build, the staged build, the channel,
and when it was staged. That build may come from the window's own check or
from the hourly heal: the window reads the installer's state each minute
and shows a build the heal staged within a minute. Quitting and reopening
River Pilot does not itself apply a staged build: a restart installs it and
restarts the daemon, and the hourly heal installs only while no River Pilot
window is open.

Clicking **Update client** runs one restart sequence
(`apps/desktop/src/restartSequence.ts`, whose rules head the file): the
window drains this machine's daemon, which then starts no new turn (queued
messages and peer events wait), and the control says **Getting ready to
restart…**; while turns already run, it says **Restarts when N turns
finish**, counting them under the drain; with none left, the update dialog
opens, modal, and saves every draft (**Saving work…**); then River Pilot restarts
under the drain (**Restarting…**), through `river-pilot-installer apply --drain`,
which drains the daemon itself and counts its turns again before the window
quits, and restarts nothing if one runs. The × beside the control's step
(**Cancel restart**), or closing the dialog, before River Pilot applies the
update leaves the sequence: the daemon starts turns again and every draft
stays. Once the update applies, the dialog cannot be closed. A step that
fails, a daemon that cannot be drained among them, ends the sequence: the
control says **Restart failed**, with the reason in its tooltip, **Retry**,
and × to go back to Update client. A reply that comes back from a sequence
that ended changes nothing, and a newer staged build ends the sequence and
needs its own click. Nothing restarts without the click. The control is a
live region, so each step is announced, and a click that replaces its
button moves keyboard focus to the next state's Cancel or Retry. It never
gives way to the rest of the status bar, which shrinks, ellipsizes or is
clipped first; in a narrow window its words shorten (**Getting ready…**,
**2 turns left**), so Cancel and Retry stay whole and clear of the pin.

The update dialog (the channel button, or Settings → About) keeps its own
**Restart**, which does not wait: it saves drafts and restarts at once,
interrupting running turns, as the dialog says. It is the only other way to
restart into a build, for someone who will not wait for a long turn; the
status bar never offers a second restart button.

With no build staged, the same control says **Update failed** when a
background check failed, a build it found failed to download or stage, or
the installer rolled an update back. Its tooltip names which (**Update
check failed**, **Update download failed**, **Update did not install**)
with the reason; clicking it opens the update dialog, which says the same
and has **Retry**. Its × hides that failure, across relaunches too, until a
check the window sees run ends without one, staging a build counting, or
another error comes, after which the first shows again should it return;
so a laptop that stays offline is not told again on every check.

With the status bar unpinned, a dot on its pin says an update or an update
failure waits, and the bar stays up while a restart runs or says why it
failed, so its steps, Cancel and Retry stay in reach.

Draft saving before **Restart** has a 10-second deadline.
Before installation, dismissing the dialog cancels the restart; once the
installer takes over, the dialog stays until River Pilot restarts or the restart
fails, so nothing is typed that the restart would lose.

## Installing and rolling back

**Restart** hands off to `river-pilot-installer apply`, which outlives the app. It
waits for River Pilot to quit and swaps the bundles with one atomic rename. On
Windows it moves the folders instead and waits up to 10 seconds for a program
that Windows still holds; if that is not enough, the installed build opens
again and the update control says **Restart failed**, with the reason. It runs
`river-pilot --river-pilot-launch-check`, then relaunches. The new build records each
launch in `~/.local/state/river-pilot/installer-ai.river.pilot/health.json`, and records health
once its update controls load. If the build cannot load, quits first, or is not
healthy within 120 seconds, the installer swaps the previous build back and
skips the failed build in automatic installs. `decide` in
`crates/installer/src/decide.rs` holds this policy as one pure function.
Exhaustive tests check it over every combination of observations.

## Renamed copies on a Mac

A copy of River Pilot under another name, such as `River Pilot Test.app`, updates
itself while it is open: it checks as often as the main app does, and
**Restart** installs the new build in place, under the copy's own name. Several
copies, on either channel, update side by side.

- Each copy keeps its own update channel, and its own installer state, lock and
  staged build, in its profile
  (`~/.local/share/river-pilot-instances/<copy>/installer/<place>/`, one folder
  for each place a copy of that name sits). It never changes the main app, its
  state or its launch agents.
- A copy does not update while it is closed. It has no launch agent, so moving
  it to the Trash removes it for good.
- With no agent to finish an interrupted update, a copy whose new build crashed
  puts its previous build back the next time it opens.
- A copy does not go back to a build from before copies updated themselves.
- A copy opened through a link of another name does not update itself, nor does
  one started with `RIVER_PILOT_HOME`, `RIVER_PILOT_DATA_DIR`,
  `RIVER_PILOT_CONFIG_DIR`, `RIVER_PILOT_HUB_COMMAND` or `XDG_DATA_HOME` set.

A copy from before this cannot update itself: replace it once with a newer
build under the same name, and it keeps its threads and settings. Renamed copies
on Linux and Windows do not update themselves.

## Installer state

State lives in `~/.local/state/river-pilot/installer-ai.river.pilot/state.json`,
with logs in `installer.log`; both are named for the app's bundle
identifier, and an app's first launch moves its state there from
`~/.local/state/river-pilot/installer`, which River Pilot apps shared before, when that
state recorded installing the build at the path it names. The state
records the app where it runs, and updates and repairs keep it there. A
renamed copy [keeps its own](#renamed-copies-on-a-mac). The installer never
installs over, swaps or repairs a bundle with another identifier.

### Replacing an app of another bundle identifier

Replacing an older River Pilot of another bundle identifier at the same path, by
dragging this app over it in Finder, leaves that app's launch agents loaded
under its own labels. Its daemon agent would keep this app's daemon running
a second time. Its installer, still named by its state in
`~/.local/state/river-pilot/installer`, would take this bundle for a damaged copy
of its own app and reinstall that app over it within the hour. So before
the window first reaches its daemon, and again when the installer adopts
the app, River Pilot boots out and deletes every agent under another label that
runs exactly this app's `river-pilot daemon run`, or, while that state names this
app's path, `~/.local/bin/river-pilot-installer heal`. That state is never moved
into this app's, since its builds are not this app's. The user's choices in
it carry over to this app's own state once: the update channel, updates
turned off, and the builds rolled back. It stays where it is, with its
updates turned off by hand (`disabled`) and marked `replacedBy`, so its
installer run by hand stops before it looks at the path. All of this runs
under that state's lock, so an older app kept at another path, a renamed
copy taking turns with this one, keeps its agents and state.

### Inspecting and turning off updates

`river-pilot-installer status` prints the state. Its `pending`
records when the first build was staged over the installed one; newer builds
staged in the meantime keep that time. Its `behind` names the channel's
build a check left alone, older than the installed one, and that one; its
`failed_check` says why heal's last check failed, which the window shows
as a failed check.
`river-pilot-installer disable` turns automatic updates off; `enable` turns them back
on. Older installs migrate on their first update: the new build's first healthy
launch records itself and schedules the agent.

### System package manager installs (`.deb` / `.rpm`)

Linux installations from the official `.deb` and `.rpm` packages mark
`"RiverPilotPackageManager": "deb"` or `"rpm"` in `/usr/lib/river-pilot/bundle.json`.
River Pilot quietly disables background update checks, in-app self-updates, and
the hourly `river-pilot-desktop-heal.timer` for these builds so `dpkg`/`rpm`
retains ownership of `/usr/lib/river-pilot`, and **Settings → About** shows that
updates are managed by the system package manager. Upgrade by installing a newer
`.deb` or `.rpm` from GitHub Releases.

## Signing

The workflow's signing secrets and variables are listed in
[Releasing River Pilot](releasing.md). The updater public key is in
`crates/installer/src/updater.pub`, and `install.sh` embeds the same key and
pins the Apple signing team by its SHA-256. Keep the app
identifier `ai.river.pilot`: user data and the macOS identity are keyed to
it.
