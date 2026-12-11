# River Pilot for Android

A native Jetpack Compose client for the River Pilot you pair it with: every thread,
grouped by warp, with the transcript, Send, Stop, questions and approvals.

It began as a port of the iOS app (`../ios`). It connects straight to your
River Pilot with the same pairing, handshake and calls, and decodes the same frames.
Four of its features need a computer whose River Pilot serves them, and each shows
only on a computer that advertises it: the Needs you cards (`needs`), the model
picker (`modelSettings`), attaching files (`attachments`) and Send joining the
running turn (`steers`). What it trusts and stores is in
[SECURITY.md](SECURITY.md); other differences are listed
[below](#differences-from-ios).

Threads opens on the selected computer's sidebar, with its Chief of Staff pinned
when a host identifies one. All follows the desktop's warp and family order.
Needs you shows the families with pending requests, alerts or failures in the
selected sidebar and placement. The sidebar menu opens **Needs you**, the inbox
of what waits on you across all computers. Swipe a thread toward the start, or
long-press it, then choose Read, Unread or Stop. Stop appears on running turns.

Pull requests groups open PRs by what happens next. Search opens on recent
results and matches thread titles, PRs and results as you type. Returning from
a thread restores the list or search that opened it.

New message sends to an existing thread or starts one on a computer that advertises
`newThreads`, optionally in a warp. Inside a thread the oldest pending request
appears above the composer. When that request has a single question, the composer answers it. Stop is available during a running turn on a connected computer.

## What a thread offers

- **Send joins the running turn.** A message sent while the thread works
  reaches the agent at its next model call, as Enter does on the desktop.
  **Send after the turn**, under the message box while a turn runs, holds the
  message until the turn ends. Send joins the turn only on a computer that
  takes a steer from a phone safely; on an older one every message waits for
  the turn, as before. A message that joins the turn is sent once: if the
  computer does not confirm it, it shows as not sent with Retry, and the phone
  never sends it again on its own. A message the phone keeps to deliver later
  always waits for the turn: one for a computer it cannot reach, and one sent
  behind a message the computer has not confirmed yet. It may arrive hours
  later, after a Stop the phone never saw, and joining the turn would undo that
  Stop. Like any message, it still starts an idle thread when it arrives. One
  sent to a thread that waits on a question also waits: on an older computer,
  joining the turn would skip the question. And if a message that joins the
  turn crosses a Stop on its way, reaching the computer while the stopped turn
  is still ending, the computer keeps it queued behind that Stop.
- **A message that waits can be changed.** Under each queued message, **Edit**
  opens its text, **Send now** sends it without waiting, and **Delete** drops
  it. The computer holds the message back while the editor is on screen.
  Cancel discards the edit and releases the message. Leaving the thread
  releases the message and keeps your unfinished edit on the phone. If the
  computer sends or removes the message before you return, open **Saved queued
  edits** in the conversation or **Saved drafts** in Settings to copy or
  discard your text. A release the computer did not confirm is sent again when
  the computer next loads. If a
  save is not confirmed, the editor stays open and says so. One left open on
  the desktop reads "Being edited"; Edit then Cancel releases it.
- **Attach files.** The **+** beside the message box opens the system's file
  picker, on a computer that advertises `attachments`. Each file, up to 8 MB,
  goes to the computer when it is picked, so attaching needs a connected
  computer. Files go one at a time, each confirmed before the next, and a file
  picked while the computer is still reloading waits for it, up to 30 seconds.
  A file waits for the computer's answer as long as the connection lives; if
  the connection drops, the file fails with it and the next goes on the new
  connection, so two never wait on one connection together. A file the
  computer never answers on a connection that stays up holds the files after
  it; bringing the app back after a few seconds in the background replaces
  the connection and releases them. The message then
  names the file there: the agent gets a picture as a picture and any other
  file as a path it can read.
- **Pictures show.** A picture attached to a message, or one a reply names
  with `![…](path)`, is read from the thread's computer when it scrolls into
  view. A path in a reply starts in the thread's working folder. A tap shows
  the picture whole. A picture on the web is a link, and an SVG shows by its
  name. A retired thread the computer lists by its title alone has no working
  folder here, so a picture named by a relative path shows as its description.
- **Model.** The thread's menu has **Model…**, on a computer that advertises
  `modelSettings`: the model, its reasoning effort and its context window, as
  the desktop's picker offers them. Apply sends all three. A retired thread the
  computer lists by its title alone has no **Model…**: its settings are not
  known here.
- **Force stop asks how much to end.** **Force stop…** in the thread's menu
  ends the agent's session, or that and every process its tools left running.
- **Cancel one tool call.** The details of a "Working" row offer **Cancel this
  call** on a call that has not ended. The turn goes on.
- **Resume and Dismiss.** A thread that lost its connection mid-turn offers
  **Resume**, which starts the recovery turn the desktop's Resume starts. A
  thread that stopped on an error offers **Dismiss**, which clears the error
  and leaves the thread idle.
- **Alerts.** An alert the computer raised on a thread shows at the end of its
  conversation until you dismiss it there or on the desktop.

## Across threads

The sidebar menu has three more entries.

- **Needs you** lists what waits on you on every computer, oldest first.
  Pending questions and approvals come first, each answered in place. A
  decision shows with its question: what it waits for, its context and the
  choice its thread recommends. Pull requests and actions follow as cards, on a
  computer that advertises `needs`. **Done** resolves an action. **Dismiss**
  moves an item under **Dismissed**, where **Restore** puts it back. The
  computer keeps both, so the desktop's board shows the same list. A memory
  proposal is settled on the desktop.
- **Stop all threads…** stops every running turn and pauses every persistent
  thread on the computer shown and the hosts linked to it, after a
  confirmation.
- **Resume stopped threads** releases what Stop all paused.

## Interface sizing

Use the [iOS type roles and layout metrics](../ios/River Pilot/Views/Theme.swift) as
the reference for new screens. The [Android theme](app/src/main/kotlin/ai/river/pilot/ui/Common.kt)
maps those roles to Material 3 Expressive with scalable text in `sp`.
The thread composer grows from one to six lines. Its Send and Stop actions
keep a touch target of at least 48 dp as the text grows.

## Install

On the phone, open
<https://github.com/riverai-org/river-pilot/releases/tag/river-pilot-android/latest>
and tap **Download river-pilot-android.apk**. Open the file and allow
your browser to install apps when Android asks.

Once installed, signed release builds check `river-pilot-android/latest`
automatically in the background (and on demand under **Settings → Updates**).
When a newer release is available, the app shows an update banner, downloads
the APK into private cache, verifies its SHA-256 against `SHA256SUMS` and its
signing certificate against the installed build, and hands it to Android's
`PackageInstaller` for a one-tap update confirmation. Development (`dev`) and
debug builds do not auto-update.

A phone whose policy blocks apps from outside the Play Store cannot install it.

Then pair it with your River Pilot ([docs/phones.md](../../docs/phones.md)). The phone
must reach your computer over a network you set up: the same Wi-Fi, Tailscale
or WireGuard. On the computer, open River Pilot's Settings → Phones, turn on **Allow
phones to connect**, choose an address the phone can reach, and choose **Pair a
phone**. In the app, tap **Scan the pairing code**, or paste the link. A
`river-pilot://pair` link opened from another app asks before it pairs.

### From a checkout

```sh
apps/android/scripts/android-dev.sh
```

This builds a debug APK, checks its native libraries as CI checks the release
APK's (`scripts/check-native-libs.py`), and installs it over USB. Android treats it as a
different signer from the release, so uninstall one before installing the other.

Use Android SDK platform 37 and a JDK 17 or newer to start Gradle. The wrapper
provisions JDK 25 for its daemon. The scripts use Android Studio's JDK and
`~/Library/Android/sdk` when `JAVA_HOME` and `ANDROID_HOME` are unset.

The app packages River Pilot's native library, the Rust crate `river-pilot-mobile-ffi` (the
Iroh connection, its hello and pairing), for each ABI it ships. The
`:app:rustLibrariesRelease` and `:app:rustLibrariesDebug` tasks build it with
[cargo-ndk](https://github.com/bbqsrc/cargo-ndk), which needs the workspace's
Rust toolchain with the Android targets
(`rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android`),
`cargo install cargo-ndk --version 4.1.2 --locked`, and NDK r27d
(`sdkmanager "ndk;27.3.13750724"`, or `ANDROID_NDK_HOME`). cargo-ndk aligns
the 64-bit libraries for 16 KB pages, and the tasks package only the crate's own
library. Android Studio on macOS starts Gradle without your shell's `PATH`, so
the tasks that run cargo, these and the kit's, also look for it in
`$CARGO_HOME/bin`, or in `~/.cargo/bin` when `CARGO_HOME` is unset. Without
`ANDROID_NDK_HOME`, cargo-ndk takes the newest NDK of the SDK at `ANDROID_HOME`,
or at `~/Library/Android/sdk`. Release builds take the workspace's
`mobile-release` cargo profile (fat
LTO, one codegen unit: arm64's library is 12.5 MB rather than 17.6 MB, and takes
about three minutes per ABI on four cores); debug builds take `release`, which
builds faster, unless `-PriverPilot.debugRustProfile=mobile-release`.
`-PriverPilot.rustAbis=<abi>` builds it for one ABI only, and
`-PriverPilot.rustLibrariesDir=<dir>` packages libraries built already
(`<dir>/<abi>/libriver_pilot_mobile_ffi.so`) in both variants, building none. CI
builds each ABI in a job of its own; beside them, a job runs
`scripts/android-test.sh checks`, which needs no Android native library, and
keeps the Kotlin binding it generated. Once both are done the APK check and
release jobs hand the three libraries and that binding to
`scripts/android-test.sh apks` and `scripts/android-release.sh`
(`RIVER_PILOT_RUST_LIBRARIES`, and `RIVER_PILOT_KOTLIN_BINDING` for the kit's
`-PriverPilot.kotlinBindingDir`), which then build no Rust.
`-PriverPilot.rustCrate=<crate>` packages another crate in its place.

The `:app` module contains Android entry points and the Compose UI. The JVM
`:kit` module owns the connection, storage and synchronization, and needs a JDK
and cargo, not the Android SDK: `./gradlew --configure-on-demand :kit:test`
runs its tests. Its build makes the native library for this computer, with its
`jvm-host` feature (`:kit:hostLibrary`), and generates the Kotlin binding from
it with UniFFI (`:kit:kotlinBinding`, package `uniffi.river_pilot_mobile_ffi`, in
`kit/build/generated`); the tests load that library through JNA. Run `./gradlew checkKotlinFormat` for the advisory Kotlin
formatting check. New Kotlin files follow ktfmt's Kotlin style. When adopting
it in an existing file, format that file and remove its path from
`gradle/ktfmt-baseline.txt`. Use `-PformatAll` to report formatting
differences across the entire project.

## Release

Every push to `main` and every `release-*` tag runs the **River Pilot Android**
workflow and publishes a signed APK automatically. To trigger a release
manually, run the workflow on `main` with **release** checked:

```sh
gh workflow run river-pilot-android.yml --ref main -f release=true
```

It runs the tests, builds and signs the APK (verifying the signature with
`apksigner` and failing closed if any signing secret is missing), and publishes
it as the GitHub release `river-pilot-android/<version code>`. It then points
`river-pilot-android/latest`, the page the install link opens, at that release.
That page holds no APK of its own; it links to the numbered release's.

The version code is the workflow's run number, so each release installs over the
one before. It is also the version the app shows in **Settings → Advanced → Build** and
Android shows in the app's info; a build from a checkout shows `dev`. A failed run can be run again: it keeps an APK it already published
and finishes the rest. Rerunning an older run publishes its release but does not
move `river-pilot-android/latest` back.

A release build carries `THIRD-PARTY-NOTICES.txt` as an asset, and
**Settings → Third-party licenses** shows it; a debug build carries none, and
says so. The Gradle task `thirdPartyNotices` lists the libraries of the release
runtime classpath with their jars and POMs, and
`../../scripts/third-party-notices.py --app android` writes the file from them
(docs/building.md#third-party-notices). It needs `python3`, and fails the build
on a library whose license `deny.toml` does not allow or whose notices it cannot
find. `scripts/check-notices.sh` checks the release APK carries that file.

### The signing key

Android installs an update only when it is signed with the key of the installed
build. Losing the key means everyone uninstalls and reinstalls, so keep a copy of
the keystore and its passwords outside GitHub, which never shows a secret again.

Create the key once:

```sh
keytool -genkeypair -keystore river-pilot-android-release.jks -alias river-pilot \
    -keyalg RSA -keysize 4096 -validity 10000 \
    -dname "CN=River Pilot Android, O=Your Organization"
```

`keytool` asks for a password. Then store four secrets in the repository's
`mobile-release` environment ([Releasing River Pilot](../../docs/releasing.md)):

| Secret | Value |
| --- | --- |
| `RIVER_PILOT_ANDROID_KEYSTORE_BASE64` | `base64 < river-pilot-android-release.jks` |
| `RIVER_PILOT_ANDROID_KEYSTORE_PASSWORD` | the keystore password |
| `RIVER_PILOT_ANDROID_KEY_ALIAS` | `river-pilot` |
| `RIVER_PILOT_ANDROID_KEY_PASSWORD` | the key password; the same one unless you set another |

```sh
base64 < river-pilot-android-release.jks | gh secret set RIVER_PILOT_ANDROID_KEYSTORE_BASE64 --env mobile-release
gh secret set RIVER_PILOT_ANDROID_KEYSTORE_PASSWORD --env mobile-release
gh secret set RIVER_PILOT_ANDROID_KEY_ALIAS --env mobile-release --body river-pilot
gh secret set RIVER_PILOT_ANDROID_KEY_PASSWORD --env mobile-release
```

Each release's notes give its signing certificate's SHA-256. It is the same for
every release made with this key.

To build a signed APK without the workflow, set `RIVER_PILOT_ANDROID_KEYSTORE_PATH` to
the keystore's absolute path and the other three variables to the values above,
then run `scripts/android-release.sh <version code>`.

## Tests

```sh
apps/android/scripts/android-test.sh
```

It runs the `kit` tests and headless Compose journeys against fixtures, runs
Android lint, builds the release APK, checks that it carries its
third-party notices and native libraries only for the ABIs the app is built for
(arm64-v8a, armeabi-v7a and x86_64), aligned for 16 KB pages, River Pilot's own
defining exactly one `JNI_OnLoad` (`scripts/check-native-libs.py`), and that R8,
which minifies it, kept the names River Pilot's native library and JNA reach at run
time and removed none of the binding's or JNA's members (`scripts/check-r8-keeps.py`,
against R8's `mapping.txt` and `usage.txt`), and tests
`scripts/android-publish.sh`, `scripts/check-notices.sh`,
`scripts/check-native-libs.py` and `scripts/check-r8-keeps.py`. The tests need
no device or emulator. `android-test.sh checks` runs only the tests and lint,
which compile the debug variant without packaging it, and `android-test.sh apks`
only builds and checks the release APK.

The `kit` tests read `../ios/Fixtures/*.json`, the frames `river-pilot-core`'s
`ios_fixtures_tests` writes from the real `Store`. Both phone clients are checked
against the same files, so after a protocol change regenerate them as
`../ios/README.md` says and run both suites. `TurnsTest` also decodes the
replies of `turns`, `items` and `body` in `../sync/fixtures`, which
`river-pilot-sync`'s tests write.

`RelayClient` and `ThreadStore` run on a virtual clock against a scripted socket;
`TransportTest` drives the OkHttp transport against a local server. `IrohTest`
and `PendingRemovalsTest` drive the Iroh route, its races and pending removals
through in-memory fakes of the native library's objects (`Dial`, `Session`,
`Race`, `PhoneClient`), on the same clock. `NativeCoreTest` and
`MobileCoreHostTest` run the native library itself: an endpoint's life, one
endpoint per transport key, a cancelled dial, the link parser, and the
Android hook bound as the library loads.

`scripts/android-test.sh direct` builds `river-pilot-daemon` from this checkout and
from the latest release before Iroh (`OLDER_DAEMON_REF`), and runs
`IrohE2ETest` against them: each computer in a home of its own under `/tmp`,
phones on the loopback only, with no relay and no lookup. The phone is the kit
as the app wires it, with software keys. It pairs over Iroh showing the
computer's six digits, once allowed; a denied phone is refused, a cancelled
attempt ends its code, and a revoke ends a live connection. A phone paired over
`wss://` before Iroh moves to Iroh by itself with calls going on, keeping its
row; goes back to `wss://` when the computer is rolled back; and moves again
once it is updated. On the pinned path, a stranger's key and another
certificate are refused.

## Differences from iOS

- **No notifications.** Neither app sends or receives push notifications:
  what waits on you shows under Needs you in Threads while the app is open.
- **Conversation.** Foreground assistant prose appears in transcript order.
  Tool calls, reasoning and background items fold into the working row.
- **A turn reads as the desktop draws it.** The reply that ends a turn's work
  stands apart from the progress notes before it, under a rule. A
  `notify_user` message that answers what the user typed while the thread
  worked (the host's `answers` field) is a card labelled Answer; when other
  messages lie between the two it quotes the question, and the question shows
  "Answered". A tap on either shows the other. A run of work shows its duration and what
  its tools did, such as how many files it read or commands it ran. A compact
  run supplied by the computer shows its step count. While the turn runs, the row
  shows the current action and elapsed time. Tap a tool to read each named
  argument and its output.
- **Links in replies follow the desktop.** Bare web addresses, pull request
  references (`#N` in the thread's workspace repository, which the snapshot's
  `repoUrls` and the `river-pilot-repo-urls` event carry, `name #N` and
  `owner/repo#N`) and `thread:<id>` mentions are links; a mention opens that
  thread on the host that owns it.
- **Liveness.** OkHttp has no call that sends one ping and waits for its pong. It
  pings every 10 seconds itself and fails the socket when a pong is still missing
  at the next ping. A pong may take 10 seconds, as on iOS, and a dead connection
  is found within 20. The phone delivers incoming events in order and keeps
  the socket reader free to handle heartbeats. On reconnect, the phone applies
  frames the old socket already accepted before loading fresh snapshots. This
  also happens when an incoming burst fills the receive buffer.
- **Multiple paired computers.** The app can pair directly with multiple
  computers (**Settings → Computers → Add a computer**) and keeps all paired
  computers connected simultaneously in the foreground, multiplexing them into
  **Threads**, **Needs you**, **Pull Requests**, and **Search**. Forgetting a
  computer removes only that pairing and its cached previews.
- **Back from the background.** Android may freeze the app or block background
  sockets via its `APP_BACKGROUND` firewall. After 15 seconds in the background
  (unless a pairing confirmation is awaiting Allow), the app pauses settled
  connections and releases idle Iroh endpoints. Returning to the foreground
  resumes all paired computers; after more than 5 seconds away the app replaces
  stale sockets and loads every desktop again, without waiting for a missing
  pong. If there is no socket, it starts a new connection attempt in place of
  one left from the background, and the next retry follows after 0.5 seconds:
  the failures of the background attempts do not lengthen it.
- **A thread says whether it is current.** A line above the message field reads
  "Connecting to River Pilot…", "Offline, retrying: …" with the reason,
  "Waiting for … to connect" or "Checking for new messages…", with a progress
  bar while the app is working. It shows at once; the "Offline" button in the
  top bar still waits 8 seconds, as on iOS. After a check it reads "Up to date"
  for 2 seconds and then goes, and a thread that is current when it opens shows
  no line.
- **Pull up to refresh.** Dragging up past the newest message reloads the
  thread's desktop and checks the connection, once per drag. A check already
  running is left to finish.
- **Why River Pilot is unreachable.** The message names the step that failed: the
  name did not resolve, there is no route, or River Pilot did not answer in time.
  Settings → Advanced keeps the last failure and when it happened. The thread
  shows whether messages are reconnecting, loading, or up to date.
- **Pairing codes are scanned in the app.** Android's camera apps do not open
  `river-pilot://` links reliably, so the app scans the code itself with ZXing
  (Apache-2.0), which asks for the camera only then. iOS uses the Camera app.
- **Messages load before you open them.** After each snapshot, `ThreadStore`
  refreshes the transcripts it holds and loads the first page of up to four
  threads per desktop that wait on you, are unread, or are running, and it
  loads a thread when an event makes it one of those. Live events then keep
  them current. Loading a thread this way does not mark it read, and these
  transcripts are the first the in-memory cache evicts. iOS loads a thread
  only when it is opened.
- **Messages load as `turns`, without tool output.** A desktop that advertises
  the `turns` and `items` capabilities is asked for `turns`: the conversation in
  rows, with each run of tool calls and reasoning summed up as one entry. The
  newest page is about 16 KiB; `transcript_page`, which carries every call with
  its output, is typically several hundred. What a row leaves out is read when
  it is needed:
  - A row cuts every text to 1 KiB. The app reads the rest of each prompt and
    reply it shows with `body`, four at a time, and shows the cut text with "…"
    until then. If that fails, the message offers to try again. A text over
    256 KiB is read only when you tap **Show the whole message**; that holds
    for a reply still being written too, which shows its first chunk. After a
    refresh, a reply keeps the text already read while the desktop's count of
    its writes (`rev`) is the same; otherwise it is read again.
  - A "Working" row's details read the run's calls with `items`: each call with
    its arguments. A call's output, and the rest of a long reasoning text, is
    read with `body` when you tap **Show output** or **Show all**.
  - The desktop writes rows after the items they sum up, and may be behind. So
    the newest page ends with the items from its newest row on, read with
    `items`: what the rows do not hold yet, and that row as it is now. Opening
    a thread is two calls.
  - A run that is not finished is read with `items` when its page loads, and
    so is a reply a row holds as still being written or a question it holds as
    pending, which may have ended since. A live event names an item by id and
    carries no seq, so it can only update an item the transcript holds. When an event that arrived during the load
    delivered an ended item the page still does not name, every run of that
    page is read, so the item is matched by id. If any of these reads fails,
    the load fails and the thread offers to try again.
  - A question's strings are also cut to 1 KiB in a row. A pending question is
    shown whole from the snapshot; one already answered stays cut.

  iOS shows the cached `turns` rows first and then loads `transcript_page`. A
  desktop from before these capabilities is asked for `transcript_page`, as
  before; that path can go when no supported desktop lacks them.
- **Load earlier reads on to a message.** A page that holds only tool calls,
  reasoning and other background items joins the "Working" row and shows
  nothing new. One tap reads up to 10 pages until a row the conversation does
  not have yet appears or the history ends. At that limit the thread says only
  background work was found, and the next tap goes on.
- **Retired threads come as titles.** The app asks for the thread list with
  `retired: false`, as iOS does: a retired thread that is read and has nothing
  open is sent as its title alone, without its row, its edits or its
  repository. Such a thread still opens. Its `#N` references are plain text
  until the desktop next sends `river-pilot-repo-urls`, which carries every thread's
  repository.
- **Offline reading and sends.** The phone stores bounded previews of recent
  conversations and sidebars in private storage excluded from backups.
  Unsent drafts use up to 128 private files and 32 MiB on this phone. At either
  limit, the editor keeps the new text in memory and offers Retry. Sending or
  discarding another draft frees its space. If a conversation disappears,
  open **Saved drafts** in Settings to recover its text, see its attachments,
  or discard it. If the new-message sheet cannot read a saved draft, use
  **Retry** to read it again or discard the damaged draft to start a new one.
  On a computer that advertises `commands`, the phone saves a new message before
  delivery and reuses its identifiers on reconnect. After 24 hours an unsent
  message offers Retry and Delete. Older computers use the existing online send.
  A saved message that carries files is kept in `outbox-2.json`, beside
  `outbox.json`. A build from before attachments reads only `outbox.json`, so
  after a downgrade it never sends such a message as a plain one under the
  same command; it waits there for the next upgrade.
- **Android 8.0 (API 26) or newer.**
