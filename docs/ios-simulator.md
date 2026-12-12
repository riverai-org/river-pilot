# iOS Simulator and Android Emulator

**Simulator** is a workspace-pane view wherever Xcode (macOS) or the Android
SDK (`emulator` and `platform-tools/adb`, on macOS and Linux) is installed:
choose it in the workspace views, bind `open_simulator`, have an agent call
`ui({action: "open_document", document: "simulator"})`, or have an agent boot a
simulator or launch an app (which opens the pane automatically). It lists the
local iOS simulators and Android virtual devices, starts one that is off, and
shows the chosen device live. Until you pick a device yourself or detach, the
view follows the device a local agent is acting on (or the device booted last)
and refreshes the device list as soon as an agent targets a simulator. Click and
drag on the screen to tap and scroll; with the screen focused, typing goes to
the device. Touches and keys on an iOS simulator need Xcode 27 or later; with an
older Xcode the view shows the screen with a note, and the tool says so.

Its toolbar, and with the screen focused its shortcuts:

- **Home** (`⌘⇧H`), **Lock** (`⌘L`), the volume buttons (`⌘↑` and `⌘↓`,
  shortcuts only), and on an Android device **Back**.
- **Rotate** a quarter turn: the button and `⌘→` clockwise, `⌘←`
  counter-clockwise, once per press. A rotation never holds up a touch or key
  sent after it. iPhone Duo has no Rotate: it turns with its fold, not by
  rotation, and the tool refuses to rotate it.
- **Save screenshot** (the button only; `⌘S` stays the menu bar's Save): the
  screen at full resolution, as a JPEG on the Desktop (the home folder where
  there is none), named for the device and the time. It works on a screen that
  only shows, too.
- **Display**: the stream's frame rate (60, 30, 15 or 5 a second; 30 to start
  with) and resolution (Full, or at most 900, 600 or 360 pixels wide; 900 to
  start with), kept for the next time, plus per-device **Allow agent on this
  device** and the global **Agent simulator tools** toggle.
- On a foldable, iPhone Duo (Xcode 27.1 or later) or an Android virtual device
  with a hinge sensor: **Closed** (0°), **Half** (110°) and **Open** (180°),
  and, while the pointer is on them, a slider for the hinge from 1° to 179°.
- **Detach** stops showing the device and leaves it on; **Attach**, or picking
  a device, shows it again. **Off** shuts the device down. See
  [Which devices River Pilot shuts down](#which-devices-river-pilot-shuts-down).

The view follows the screen as it changes: a device that turns, or a foldable
that switches between its cover and inner displays, is drawn and touched as it
shows now. An Android foldable is followed whoever folds it. An iPhone Duo on
Xcode 27.2 is followed only where River Pilot can see the fold, as the next
paragraphs say.

Agents on a host with Xcode or the Android SDK get the `simulator` tool, which
drives the same devices: list, boot, shut down, install a built `.app` (iOS)
or `.apk` (Android), launch an app (an iOS bundle ID, or an Android package
name or `package/.Activity` component), open a URL, inspect an Android
emulator's UI accessibility tree and diffs (`inspect`, with `@eN` refs and
`interactionHash`), release Android's `UiAutomation` slot (`release_a11y`),
take a screenshot (saved as a JPEG for `view_image`), rotate it a quarter turn
(`left` or `right`; not iPhone Duo, which turns with its fold), fold a foldable
(`pose`: `closed`, `half_open` or `open`, or `angle`, from 0 to 180 degrees),
tap, swipe, type, press a key, and press Home, Lock, VolumeUp, VolumeDown or,
on Android, Back. On Android, `tap`, `swipe` and `type` also accept `@eN`
`ref_id`, `resource_id` or `target_text` selectors with an optional
`if_interaction` guard. Coordinates are points (dp on Android) from the
top-left of the screen. A device is named as `list` names it, an iOS UDID or
`android:<AVD>`; a `simctl` selector such as `booted` or `all` is refused.

River Pilot drives iOS simulators itself, with nothing else to install: it loads
Xcode's CoreSimulator and SimulatorKit at run time, reads the device's screen,
and sends touches and keys to its input service. It rotates one with Xcode's
`xcrun devicectl device orientation rotate`, which runs until it ends or the
call is stopped, and then is ended with whatever it started. It folds an
iPhone Duo through the device's own hinge control, the one Xcode's Device Hub
uses, and shows its cover display up to 15° open and its inner display past
that. It tells the two displays apart by size: the cover is the one of the
device type's main screen. Where the device's displays say which one is on, a
fold made in another window, by an agent or in Xcode is followed within half a
second.

On Xcode 27.2 they do not: every display of iPhone Duo says it is on. There
River Pilot goes by the last fold set from River Pilot, which the app (whose view folds)
and the daemon its agents run in share: each keeps the folds it sets in
`simulator-fold.json`, in the daemon's data directory, under the device and the
boot it was made in, and follows the other's from there within half a second.
A fold in the view is followed by an agent's session, a fold by an agent by
the view, and both outlast a restart of the app or the daemon. This holds where
the window's daemon is on this computer; a window linked to a daemon on another
computer keeps its folds to itself. Still:

- a fold made in Xcode or Device Hub is not followed, by the view or by an
  agent, until the next fold from River Pilot;
- a fold from an earlier boot of the device is never followed: a device shut
  down and started again shows its cover display, where it starts, until it
  is folded again;
- where River Pilot cannot tell which boot a device is in, each process follows only
  the folds it set itself meanwhile;
- the app and the daemon each write the whole file, with no lock between them:
  a write in one can undo the other's made at the same moment, whether a fold
  of another device, or a listing that drops a fold of an earlier boot and so
  loses a fold the other process just made. The fold lost is followed again
  from the next fold set from River Pilot.

The angle the view shows is the last one set from River Pilot in the device's boot.

For an Android emulator, River Pilot starts the chosen AVD headless and waits up to
three minutes for it to finish booting; one that exits or does not boot in time
is stopped, with everything it started. It reports the emulator ready only once
Android has also handled its boot broadcasts, which relaunch the apps on screen,
so a tap in the first seconds after a boot is not lost. A booted emulator keeps
running after the call until it is shut down. Stopping River Pilot's daemon stops an
emulator the daemon booted. A restart of the daemon to delete local history or
for a full reset leaves it running on macOS only: on Linux, systemd's default
`KillMode` ends it with the daemon. A
shutdown that has not ended it within 30 seconds says so and leaves it running. River Pilot streams its frames and sends
touches, keys and buttons over the emulator's own authenticated gRPC endpoint
on this computer (`EmulatorController`, found from the emulator's
`pid_<pid>.ini`), whether River Pilot or someone else started it, and rotates and
folds it through the same endpoint's rotation and hinge sensors, and installs,
launches and opens URLs with `adb`, aimed at that emulator alone. Each `adb`
or `emulator` command River Pilot runs has a limit (3 seconds for a reading, 60 for
an install, launch, URL or key press) and is ended, with whatever it started,
when it passes it or the call is stopped. Physical Android devices are not
listed or controlled.

An AVD with keyboard input off (`hw.keyboard=no` in its `config.ini`, which
`avdmanager create avd` writes; Android Studio turns it on) takes no keys over
gRPC: the emulator drops them. On such an AVD, Back, Home, Lock and the volume
buttons are pressed with `adb shell input keyevent` instead, pressing a special
navigation key (`key`) still requires `hw.keyboard=yes`, and typing (`type` or
typing in the Simulator view) or entering non-ASCII Unicode text pastes through
River Pilot's authenticated on-device accessibility helper (`river-pilot-a11y.dex`),
suppressing Android 13+'s clipboard preview overlay and restoring the prior
clipboard.

When `inspect`, selector targeting or clipboard paste runs on an Android
emulator, River Pilot pushes `river-pilot-a11y.dex` to `/data/local/tmp/` over the
local ADB server (`127.0.0.1:5037`) and starts `app_process` with a random
32-byte secret on `stdin`, speaking over an authenticated `localabstract:`
socket with no host port forward. Because Android allows only one
`UiAutomation` client at a time, River Pilot disconnects the helper automatically
after 30 seconds of inactivity (and immediately on `shutdown`, consent
revocation, or `release_a11y`), so Espresso and `connectedDebugAndroidTest`
suites can run alongside the Simulator view.

An emulator that checks signed tokens (`grpc.jwks`) gets a key of River Pilot's
own: its private half stays in River Pilot's memory, and its public half goes into
the emulator's `grpc.jwks` folder as `river-pilot-<pid>-<id>.jwk` while River Pilot uses
the emulator, and is removed after. A file of that name a River Pilot that ended
early left behind is removed the next time River Pilot connects to an emulator
there; nothing else in the folder is touched. An emulator's own token
(`grpc.token`) is only read, never logged or written anywhere.

Where neither Xcode nor the Android SDK can be found, as on Linux without the
SDK or on a Mac without either, the view and the tool are not offered.

## Which devices River Pilot shuts down

River Pilot shuts down on its own only a simulator or emulator it started itself,
once nothing it started or used it for needs it any more:

- one an agent booted, when that thread retires or is deleted, unless the view
  or another thread uses it then;
- one the view booted, when the user quits the app, or 10 minutes after the
  view detached from it, unless the view attaches again, or an agent or
  another window uses it meanwhile.

A thread that uses a device River Pilot booted, or a view that shows one, keeps it on
until it is done too. River Pilot never shuts down on its own a device someone else
started (Xcode, Device Hub, Android Studio, or one that was already starting
when River Pilot asked), one shut down and started again since, or one whose boot it
cannot tell: only a device still in the boot River Pilot started is River Pilot's. Off, and
an agent's `shutdown`, shut a device down whoever started it.

River Pilot tells a boot apart from every other by what CoreSimulator keeps for the
device, read in River Pilot's own process without starting a program: when it last
booted (`lastBootedAt`, to the whole second), which changes on every boot of
it, through River Pilot, `simctl`, Xcode or a shutdown and boot in a row, and never
while one boot runs. An Android emulator's boot is its process. A boot River Pilot
started is recorded only where the boot read began while River Pilot's ran and River Pilot
neither booted nor shut the device down in between; else, and where its boot
cannot be read right after, it is never recorded, and so never shut down on its
own, and the daemon's log says so at `info`, naming the device and why.

A device's boot is read with none of its locks held: Off, Detach and Attach
never wait behind it, only behind a boot or shutdown of the device under way.
The device's entry stays in memory across that read, so an Attach, agent call,
Detach or second boot landing meanwhile joins or updates it (and cancels a
pending shutdown) instead of being lost.

The daemon adds no shutdown when it stops or restarts: what River Pilot booted, and
for whom, is recorded in `simulator-owned.json` in the daemon's data directory,
which outlives the daemon, and is shut down later as above, so nothing is shut
down twice or by mistake. iOS simulators, which CoreSimulator runs, stay on
across a stop of the daemon. An Android emulator the daemon started still ends
when the daemon stops, as above, an upgrade on macOS included (launchd stops the
daemon with SIGTERM); only the restart for a deletion of local history or a
full reset leaves it running. A Detach timer is kept in the daemon's memory
only: a stop or restart within those 10 minutes ends it, and the device stays
on until its window quits or the user turns it off. Quitting the app shuts down
what its view alone booted; an app restarting for an update does not.

The view asks the window's daemon to boot, shut down, attach to and detach from
a device, where that daemon is on this computer and recent enough to keep this
record. A window whose daemon is older, or on another computer, boots and shuts
down devices itself, and River Pilot shuts none of those down on its own. While a
window from before this is connected to a daemon on its computer, that daemon
shuts nothing down on its own, since the window may be showing the device.

Deleting local history removes the ownership record (`simulator-owned.json`):
River Pilot then shuts down none of the devices it started on its own. Deleting local
history keeps `simulator-consent.json`; a full reset removes both the shared
folds (`simulator-fold.json`) and `simulator-consent.json`.

## Agent consent and approvals

Agent access to local simulators is denied per device by default:

- **Per-device consent:** the first time an agent targets a concrete simulator
  UDID (an iOS UUID or `android:<AVD>`), River Pilot asks you to approve agent
  access to that device. Once allowed, consent is persisted across sessions in
  `simulator-consent.json` (mode `0600`) in the daemon's data directory and can
  also be granted or revoked from the Simulator pane (**Let agent use it** or
  **Display → Allow agent on this device**). Selectors such as `booted` or
  `all` are always refused and never bypass per-device consent. Concurrent calls
  targeting the same device serialize their first-time prompt so duplicate
  approval cards are never shown.
- **App and URL action approvals:** `install`, `launch`, and `open_url` ask for
  approval (`simulator_action`), which you can allow once or for the rest of
  the thread (and take back at any time via **Ask again**).
- **Global toggle:** turning off **Agent simulator tools** in the **Display**
  menu refuses every agent `simulator` call (including `list`) while keeping
  the Simulator pane interactive for you.
- **Immediate revocation:** while an agent `simulator` call runs (including
  waiting on a device lock, booting, shutting down, or connecting to input),
  River Pilot rechecks consent every 50 ms and inside the device lock before starting
  a boot, shutdown, or device action. Revoking device consent or disabling
  agent tools cancels the in-flight call immediately.
- **Same-machine verification:** consent requests (`simulator_consent`) and
  same-machine checks create a short-lived mode-`0600` proof file in the
  kernel's local `/tmp` directory whose filename carries a random UUID `<id>`
  while its mode-`0600` body carries a separate random UUID `<secret>` (sent
  over RPC as `<id>:<secret>`, verified via `lstat`, `O_NOFOLLOW | O_NONBLOCK`,
  post-open `fstat` for regular file, mode `0600`, effective UID, exact length,
  and bounded body read) and accept only a local user session (`Actor::User`).
  Remote or linked daemon sessions are refused, and `Request::SimulatorLifecycle`
  also refuses omitted `local_probe` on shared daemons or any connection
  advertising `simulator_consent` or `shared_client`.

Mixed versions deny agent control by default in both directions:

- **Older window with a newer daemon:** the daemon still enforces
  `simulator-consent.json`, per-device consent, and action approvals; unconsented
  devices stay blocked on approval and are denied unless explicitly approved.
- **Older daemon with a newer window:** a window connected to a daemon without
  `simulator_consent` never writes `simulator-consent.json` directly, never
  reports a device or global toggle as allowed, hides consent controls, treats
  the local-daemon check as false for consent/agent UI, refuses consent toggles
  with an explicit error asking to update or restart the daemon, and refuses
  simulator `RevokeGrant` calls cleanly. Part-2 daemons that advertise
  `simulator_lifecycle` without `simulator_consent` still receive lifecycle
  requests without a local probe.
