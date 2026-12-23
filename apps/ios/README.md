# River Pilot for iOS

A native SwiftUI client for River Pilot's remote control: every thread on your computers,
grouped by warp, with the transcript, Send, Stop, questions, and approvals.
It sends no notifications: what waits on you shows under Needs you in Threads
while the app is open.
Security model: [SECURITY.md](SECURITY.md).

The app opens on Threads, with the Chief of Staff pinned above the list: the
thread that runs the others and tells you only what needs you, the one the
desktop marks as acting for you (`delegate`). Its card shows what it is
doing and how many threads wait on you, and opens its conversation. The tab
bar, drawn by the app, has Threads, Pull requests and Search, with New
message beside it. Pull requests groups every open PR as Ready to merge,
Blocked or In flight. Search lists the results your threads recorded, newest
first by day, until you type. Pull requests and Search read the host's
cached PR index and work log, without fetching full transcripts; they need a
host that advertises the `dashboard` capability.

Each root page opens with the computer it shows, a headline that states the page's
count ("4 need you"), and one bar of everything the page holds with its key.
The look is the desktop's River Pilot theme: colour means state, and buttons are ink.
Brief connection gaps leave the page in place. A sustained outage turns the
dot on the computer's mark red, and the computer's name then opens what to check;
Settings holds the connection details under Advanced.

Every message the app sends steers (`delivery: "steer"`): it joins a running
turn, as Enter does on the desktop, and on an idle thread it starts one. The app
has no other delivery, and the computer steers every phone `send` whatever it
asks for. On a host that lists `commands`, a message goes through an outbox on
disk: with no connection it shows in the thread at once and is sent when the
connection returns, as the same command each time. One not delivered within 24
hours shows "Not sent" with Retry and Delete. Stop is sent only while connected.

New message starts a thread on the computer shown, on a host that advertises
`newThreads` (`create_thread`): its first message names it, and in a chosen
warp it works in the folder of that warp's most recent thread, else in
the computer's default working folder. The phone never names a folder. Picking a
thread in the same sheet sends to it instead.

Threads follows the selected desktop's sidebar order, including replicated
threads and delegated families, each warp a card in its colour. Under All,
activity and unread changes do not move rows, and quiet threads beyond four
fold behind one row, as on the desktop; Needs you lists only what waits on
you, most pressing first. Sidebar options selects the desktop and Active or
Backlog. On computers with `placementEdits`, long press a top-level thread
or use its VoiceOver actions to move it. Backlog and Retire ask first.
Moving back to Active is immediate. Retiring an empty thread deletes it.
You can restore saved threads on your computer. Unsent messages, uploads
and answers stay in memory when you return to the list and prevent
retirement. If a thread disappears while you’re writing, expand Unsent
draft in the thread list to copy the text and attachment paths before
closing the app. A long press on a warp's header opens a sheet
that reorders and renames that computer's warps, with the desktop's own
actions (`move_warp`, `update_warp`), on a
host that advertises `warpEdits`. Opening a replicated thread still connects
to its owner.

In a thread the tab bar steps aside. A thread with an open pull request shows
it under the header with its checks, and a tap opens it on GitHub. A pending
question or approval docks above the message box, and with one question
docked, a message answers it. Stop sits in the message box while a turn runs.
A launch shows each desktop's list as its last snapshot showed it, before it
connects, and a thread opened before shows its cached turns.

If your phone supports on-device speech recognition for your language, tap
the microphone in a thread and speak when the red dot appears. Tap the
checkmark to finish dictation and add the words to your draft, or the cross
to cancel. You can also hold the microphone and release to finish, or slide
toward the text to cancel. Audio stays on your phone. Review the text and tap
**Send** or **Answer** when ready. **Stop** still stops the running turn,
even while you dictate.

## Install

TestFlight is the release channel. After the Apple setup below, each dispatch
of `river-pilot-ios.yml` on `main` builds and uploads to TestFlight.

The app connects to your River Pilot computers end to end encrypted over Iroh, directly when it can and otherwise through a relay. With relays set to **None**, it must reach them over the same Wi-Fi, Tailscale or WireGuard ([docs/phones.md](../../docs/phones.md)).
To pair, click the phone icon at the top right of River Pilot on your computer (or open its Settings → Phones) and choose **Pair a phone**. On the phone, the app's welcome leads to a page
that shows those clicks on a toy desktop, then to a scanner for the code; a link can be pasted there
instead, and the Camera app still opens a scanned code in River Pilot. You can pair multiple computers at once
from **Settings → Computers → Add a computer**; every paired computer connects simultaneously,
while **Threads** follows the sidebar order of the selected computer. **Settings → Computers** lets
you switch the selected computer or **Forget** any paired computer individually, and
**Settings → Advanced** shows per-computer connection paths and diagnostics.

What the app trusts and stores: [SECURITY.md](SECURITY.md).

## Iterate on your phone

`apps/ios/scripts/ios-dev.sh` builds Debug with automatic signing and
installs it over USB or Wi-Fi with `xcrun devicectl`.

First time only:

1. Plug the phone in, unlock it, tap **Trust This Computer**. `xcrun devicectl
   list devices` shows it as `paired`. Wi-Fi works once the phone was paired over
   USB and **Settings → Privacy & Security → Developer Mode** is on (the phone
   asks after the first install; it reboots).
2. Xcode must be signed in to the team: **Xcode → Settings → Accounts** with an
   account on your Apple team. The script passes `-allowProvisioningUpdates`, so
   Xcode registers the phone and makes the development profile for
   `ai.river.pilot` itself.
3. After the first install, open **Settings → General → VPN & Device
   Management** on the phone and trust the developer app.

From the repository root:

```sh
apps/ios/scripts/ios-dev.sh
```

## Tests

Run these commands from `apps/ios`:

- `scripts/ios-test.sh unit` runs `swift test` in `RiverPilotKit`: Rust fixture
  decoding, reducers, store, reconnect and timeout logic, TLS pins.
- `scripts/ios-test.sh sim` builds the app target and runs its unit tests on a
  headless simulator.
- `scripts/ios-test.sh direct` builds `river-pilot-daemon`, runs it in a temporary
  home with phones allowed on the loopback, and runs `DirectE2ETests`. Those
  tests pair over the daemon's pinned self-signed TLS, reconnect with the key
  alone, and check that a stranger's key and another certificate are refused.
  It then pairs a second time from inside the app on a simulator
  (`DirectAppE2ETests`), with the app's own transport and the daemon reached
  by name, where App Transport Security applies.
- `scripts/ios-test.sh e2e` runs XCUITest against `river-pilot-fake-host`, which
  serves the app as a River Pilot daemon does, over TLS pinned by the pairing link
  it mints: pair through the pairing screen, connect, send, stop, answer,
  approve, host offline and reconnect, live events. Arguments after `e2e` go
  to `xcodebuild`, such as
  `-only-testing:RiverPilotUITests/RiverPilotUITests/testApprove`. This tier and
  `perf` build the app signed to run locally rather than unsigned: the app
  keeps its device key and pairing in the Keychain, which refuses an app
  with no entitlements. Each runs on a simulator of its own, "River Pilot E2E
  <pid>", of the kind it would otherwise test on, which it creates, boots,
  and shuts down and deletes when it ends, passed, failed or stopped: the
  simulators already there are left as they were. The script signals
  nothing but its own children: INT, TERM or HUP to it stops them
  (xcodebuild, the fake host, xctrace), killing any that do not end within
  10 s, before the simulator goes. A run killed outright (SIGKILL, a power
  cut) leaves its simulator; the next e2e or perf run deletes each "River Pilot
  E2E <pid>" whose pid no longer runs, and what ran inside it ends with it.
  The killed run's fake host ends with the script, and since each fake
  host listens on ports it picks, nothing of one run holds a port the next
  needs. Perf ends and samples only the River Pilot its own simulator runs.
- `scripts/ios-test.sh perf` runs `RiverPilotUITests/PerfScenario` against
  `river-pilot-fake-host --synthetic <seed>`, a host with the shape of a heavy
  user's store (`SyntheticShape`: 1,794 threads, a live thread of 64,067
  items, items sized per kind) and invented text. Its simulator of its own
  runs the newest iOS runtime, or `RIVER_PILOT_IOS_PERF_RUNTIME` such as `26.5`,
  and is the iPhone model of an existing simulator on that runtime: the one
  named "River Pilot perf" first, then iPhone 17 (`scripts/perf-simulator.py`). It
  pairs the app with the host through the pairing screen and then empties
  the app's caches, so the launch it measures is cold. With `xctrace record` (Time Profiler, which includes Hangs)
  launching the app and recording it alone, it launches cold and warm, scrolls the list, opens the largest thread and pages back for up to
  120 s, sends, takes 30 s of live events, loses and regains the host, and
  goes to the background and back. The app's hang watchdog (Debug builds,
  launch argument `-hang-watchdog`) records every main-thread stall over
  100 ms; `scripts/perf-hangs.py` joins each to its dominant main-thread stack
  and writes `hangs.md`. `RIVER_PILOT_IOS_PERF_OUT` names the output folder,
  `RIVER_PILOT_IOS_PERF_SEED` the seed, `RIVER_PILOT_IOS_PERF_EVENTS_PER_MINUTE` the live
  rate (429, a busy minute). Frames are symbolicated from the build's
  dSYMs. CI runs it on dispatch of `river-pilot-ios-perf.yml` and keeps the
  trace and the table as an artifact.
- `scripts/ios-test.sh sync` tests `RiverPilotSync`, the Swift binding of the
  `river-pilot-sync` cache (`crates/mobile-ffi`): on macOS, on a simulator, and
  linked for a device.
- `scripts/ios-test.sh screenshots <folder>` takes the App Store screenshots, of
  the sample computer, on a new 6.9-inch simulator, and goes through the sample
  from its demo link as App Review does.
- `scripts/ios-test.sh privacy` builds the Release app for a device, unsigned,
  and runs `scripts/check-privacy.py` on it: the app must bundle
  `RiverPilot/PrivacyInfo.xcprivacy`, and must declare every required-reason API
  category its executable imports, the RiverPilotSync library's included. App
  Store Connect rejects an upload that misses one (ITMS-91053). CI runs the
  check on the tests job's Release build, which the TestFlight job needs.

`RiverPilotKit` depends on `RiverPilotSync`, whose xcframework and generated Swift are
not checked in. `scripts/build-sync.sh` builds them and needs `rustup`; every
tier and `scripts/ios-dev.sh` run it when they are missing. Run it again
after a change under `crates/sync`. Xcode resolves `RiverPilotKit` only once it
has run.

`scripts/ios-test.sh` runs the unit and simulator tiers. The E2E tier builds
`river-pilot-fake-host` from `RiverPilotKit`, makes it a self-signed P-256 certificate
with openssl, as a daemon makes its own, and starts it on loopback, on two
ports the system picks, which it writes to the run's folder. It serves
`wss://127.0.0.1:<port>/client` with the daemon's direct protocol
(`crates/relay-protocol/src/direct.rs`): it checks each hello's signature over
the nonce and the certificate's pin, which openssl computed, admits any device
key, and takes each pairing code a `/link` minted once. Each run uses a
simulator of its own, created fresh, so the first test pairs through the
pairing screen with such a link and the others find the app paired. The fake host answers calls
from `Fixtures/`, and the cache's `directory`, `sync` and `turns` from
`crates/sync/fixtures`, and takes orders on its control port, whose URL the
UI tests get in `RIVER_PILOT_E2E_CONTROL` (`/link`, `/events/<n>`, `/disconnect`,
`/connect`, `/thread/<id>/status/<status>`, `/calls`). `RIVER_PILOT_IOS_DERIVED_DATA` overrides
the derived data folder and `RIVER_PILOT_IOS_RESULT_BUNDLE` writes an `.xcresult` for
the E2E run.

Simulators need the iOS platform once: `xcodebuild -downloadPlatform iOS`.

### Fixtures

`Fixtures/*.json` are written by `river-pilot-core`'s `ios_fixtures_tests` from the
real `Store` and the relay protocol types, so the Swift decoders are checked
against what the host actually sends. After a protocol or model change, run
from the repository root:

```sh
RIVER_PILOT_UPDATE_FIXTURES=1 cargo test -p river-pilot-core ios_fixtures
cd apps/ios/RiverPilotKit && swift test
```

`sidebar_order.json` pairs a display host's raw replica metadata with the order
`Store::arrange` writes through `write_order`. It covers a child arriving before
its parent and an unwarped row between warp members. Swift compares its displayed
IDs with that Rust-written order. The Rust test fails when any checked-in
fixture differs from its producer.

## Sample computer

The demo link, `river-pilot://pair?demo`, shows the app with invented threads and
no computer. It works wherever a pairing link does: opened from another app,
pasted, or scanned. App Review uses it, since a reviewer has no paired
River Pilot. No page in the app mentions it, so the review notes must: Apple
refuses a hidden feature it was not told about. `SampleMode` makes a second `AppModel` paired
with a `SampleComputer` (`RiverPilotKit/Sources/RiverPilotKit/Sample/`), which
answers the app's calls in memory through the same handshake, client and store as
a real one. Its keys, pairing, cache, outbox and settings are its own and go on
leaving; nothing in it reaches the network or the user's computers. A call the app
starts to make must be answered in `SampleHost`, or its capability left unlisted.

## Layout

- `RiverPilotKit/` — the local Swift package with everything that is not a view:
  `Protocol` (frames and models), `Direct` (pairing links, the device key,
  the handshake with a River Pilot daemon), `Relay` (the frame client, TLS trust), `Store`
  (reducers, grouping, `ThreadStore`, `TurnCache`), `Markdown`. `river-pilot-fake-host` is its executable target, and
  `RiverPilotFixtureHost` the answers it shares with the tests.
- `RiverPilotSync/` — the Swift binding of the `river-pilot-sync` cache, built by
  `scripts/build-sync.sh`.
- `RiverPilot/` — the app: `App/` (entry), `Core/` (`AppModel`, build info, the
  hang watchdog), `Views/`.
- `RiverPilotTests/`, `RiverPilotUITests/` — simulator unit tests and local E2E tests.
- `scripts/` — `ios-dev.sh`, `ios-test.sh`.

Sources are folder-synchronized groups: a file added under `RiverPilot/`,
`RiverPilotTests/`, or `RiverPilotUITests/` joins its target without editing the project.

## Release

`.github/workflows/river-pilot-ios.yml` runs simulator unit tests on pull requests.
`.github/workflows/river-pilot-ios-e2e.yml` runs `scripts/ios-test.sh e2e` as a
separate advisory check and uploads the result bundle when it fails.
Only `river-pilot-ios.yml` on `workflow_dispatch`
(`gh workflow run river-pilot-ios.yml --ref main`), never on push, also runs
`bundle exec fastlane ios testflight` from this directory. The lane installs
the App Store profile (`match AppStore <bundle ID>` for the bundle ID in
`AppStore.xcconfig`) read-only from the match
repository `IOS_MATCH_GIT_URL` names, sets the build number to
the latest TestFlight build plus one, writes `RiverPilot/THIRD-PARTY-NOTICES.txt`
(`scripts/third-party-notices.py --app ios`; docs/building.md#third-party-notices),
archives Release with manual signing for the team `APPLE_TEAM_ID` names, from
the pinned packages alone (no package resolution), checks the archive carries
those notices byte for byte, uploads it and waits for App Store Connect to
process it. **Settings → Third-party
licenses** shows them; a build from a checkout carries none, and says so. It needs
`IOS_APP_STORE_CONNECT_KEY_ID`, `IOS_APP_STORE_CONNECT_ISSUER_ID`,
`IOS_APP_STORE_CONNECT_API_KEY`, `FASTLANE_MATCH_PASSWORD`,
`IOS_MATCH_GIT_URL`, `IOS_MATCH_APP_CLIENT_ID`, `IOS_MATCH_APP_PRIVATE_KEY` and
`APPLE_TEAM_ID`; the workflow skips the upload with a notice when any is
missing. The GitHub App those two name gives each run a read-only token for
the match repository alone (docs/releasing.md).

Settings links to the publisher's privacy policy and support page when the build
names them: the lane takes `RIVER_PILOT_PRIVACY_URL` and `RIVER_PILOT_SUPPORT_URL`
from the environment, where `river-pilot-ios.yml` puts the repository variables of
those names. Unset, the app shows no link. App Review asks for a privacy
policy inside the app.

Usage analytics need a Mixpanel project: the lane passes
`RIVER_PILOT_MIXPANEL_TOKEN` from the environment as a build setting, which
`RiverPilot-Info.plist` carries as `RiverPilotMixpanelToken`. Unset, as in
every local and test build, the app sends nothing. With it, they are on, with
no setting in the app. To try them in a simulator, build with
`RIVER_PILOT_MIXPANEL_TOKEN=<token>` among `xcodebuild`'s settings. What is
sent is listed in [docs/privacy.md](../../docs/privacy.md#usage-analytics-in-the-iphone-app);
the App Store listing's privacy answers must say the same.

The build then joins the TestFlight groups the `mobile-release` secret
`IOS_TESTFLIGHT_GROUPS` names, separated by commas, and no other; unset, it
joins none, and only a group that gets every build has it. The lane sets the
build's What to Test to its version and commit. When a group is external it
also sends the build to Apple's Beta App Review, and that group's testers get
it, by email, once Apple approves it: about a day for the first build of a
version, often at once for the next. An internal group's testers get it as
soon as it is processed. Apple reviews one build of a version at a time: while
another build of the same version is in Beta App Review, from this workflow or
anywhere else, the build goes to the internal groups only, and the run ends
with a notice naming the build it waits for. Once that review ends,
`river-pilot-ios-testflight-distribute.yml` sends the build on: dispatched from
`main` with its number (`gh workflow run river-pilot-ios-testflight-distribute.yml
--ref main -f build=<number>`), it does for a build already on TestFlight what
the upload does after uploading, on Linux and without building anything. Run
again while the review still waits, it changes nothing and says so. The log counts each group's testers and names none, since an open
repository's Actions logs are public.

## One-time Apple setup

Done once, from `main`, by someone who can dispatch workflows, after the
secrets and variables in `docs/releasing.md` are set:

```sh
gh workflow run river-pilot-ios-profiles.yml --ref main -f force=true
```

The `sync_profile` lane registers the App ID in `AppStore.xcconfig` if it is
missing, creates its `match AppStore …` profile, and pushes it to the match
repository. It fails at the end if App Store Connect has no visible app for
the bundle ID.

The App Store Connect API cannot create apps, so someone with the Admin or App
Manager role on your Apple team does these steps by hand:

1. App Store Connect → Apps: ensure the iOS app for the bundle ID in
   `AppStore.xcconfig` exists and is visible to the API key's team (Apple does
   not allow renaming an existing app's bundle ID; the app displays as
   **River Pilot**).
2. TestFlight: create the groups the builds go to, and add their testers.
   Internal testers must be users of your App Store Connect team; an
   external group takes anyone's email address, except a team user's, so
   team users test from an internal group. A group that gets every build
   also gets any other pipeline's uploads to the app.
3. For an external group, TestFlight → Test Information: the beta app
   description, a feedback email, a privacy policy URL, and the Beta App
   Review contact (name, email, phone). Apple refuses a build for review
   without them. Give `river-pilot://pair?demo` in the review notes: it shows
   the app without a paired desktop, which the reviewer won't have.
4. Name the groups for the workflow:
   `gh secret set IOS_TESTFLIGHT_GROUPS --env mobile-release --repo <owner>/<repo> --body '<group>,<group>'`.

Then `gh workflow run river-pilot-ios.yml --ref main` uploads the first build.

TestFlight builds expire after 90 days; dispatch again before then.
