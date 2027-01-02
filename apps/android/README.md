# River Pilot for Android

A native Jetpack Compose client for the River Pilot you pair it with: every thread,
grouped by warp, with the transcript, Send, Stop, questions and approvals.

It began as a port of the iOS app (`../ios`). It connects to your
River Pilot with the same pairing, handshake and calls, and decodes the same frames.
The app checks what each computer supports. For example, a computer can offer
Plans & Briefs (`documents`) without offering **Build** (`buildPlan`), or let
Send join a running turn (`steers`) without supporting an explicit queue
(`queueAfterTurn`). What it trusts and stores is in
[SECURITY.md](SECURITY.md); other differences are listed
[below](#differences-from-ios).

Tap the computer name at the top left to choose a computer or **All computers**.
Threads, Documents, Pull Requests and Search share one saved selection.
You can also change it in **Threads → More → Computers**. Documents and pull requests
follow the owning computer even when another computer supplies a copy.
Threads follows the selected computer’s warp and family order.
The Chief of Staff shortcut in the header shows an unread
dot and opens the same conversation as its list row. Tap a warp to collapse it
or **+** to start a thread in it. The sidebar menu switches between **Active**,
**Backlog** and **Retired**. Requests never filter the thread list.

The count above the tabs opens **Needs you** across all computers. Hide it with
**Show request count above tabs** in the sidebar menu. The menu still opens the
inbox. The Threads badge also counts waiting threads when they outnumber open
requests. Swipe a thread toward the start, or
long-press it, then choose Read, Unread or Stop. Stop appears on running turns.

Long-press a thread for **Peek latest**, **Mark as important** (or **Remove from
important**), or **Rename** if its computer advertises `titleEdits`. You can also
mark a thread as important from its conversation menu. Important Active threads
appear in an **Important** card at the top of Threads, even when their warp is
collapsed or quiet threads are folded, and these marks stay on the phone. You can
also move a thread to Backlog or retire it. If its computer supports
`placementUndo`, the move starts immediately. Tap **Undo** above the dock or
expand the summary to undo individual moves or the entire batch. After the bar
closes, use **Review thread moves** in the sidebar menu. Each move stays available
for five minutes in this app session. Outside text fields, Ctrl+Z or ⌘Z undoes
the latest move. Older computers that support moves ask for confirmation instead.

Open **Retired** in the sidebar menu to browse retired threads or search by title.
Threads with only a title appear under **Earlier**. Tap **Restore** to move one
back to Active when its computer is online and supports placement changes.

The Documents tab lists Plans and Briefs across computers or just the one you select.
Each full-width card loads its preview when it comes on screen. Plan cards show
progress and up to two steps. Briefs show a summary or excerpt. **Build** requires a supported,
idle thread with an empty queue. Confirm the plan revision and thread before starting.

Filter briefs by read status or archive them from the card menu. These marks
stay on the phone. The reader arrows follow the list you opened, even when
reading a brief removes it from **Unread**. The arrows slide the content, not
the navigation bar. Tap the source thread below the title or answer its pending
questions below the brief. **Rich** renders text,
cards, bars and tables without scripts, navigation or network loads. Switch to
**Markdown** when both formats are available.

Pull requests groups open PRs by what happens next. Open one to review checks,
search a failed check’s log or continue on GitHub. The arrows follow the order
of the filtered list you opened, even when checks change. Links from elsewhere
open just that PR. When the computer supports
merging, choose a method and confirm. A queued merge or one waiting for checks
is distinct from a completed merge. You can copy the PR link or a check log.
**Needs you** offers a separate merge confirmation for a ready PR with fresh status.

Search opens on recent results. Tap the magnifying glass at the top right to
search threads, PRs, results, plans and briefs, including document summaries
and owning thread titles. The field replaces the computer picker without changing
which computer you search. Tap × to clear the query and show recent results.
Back from a thread or document returns to its list or search.

Tap **+** to start a thread. Choose the computer, warp, folder, worktree and
model, or keep the defaults. On older computers without `newThreads`, **+**
asks you to choose an existing thread instead.
You can search recent folders from thread history. While connected, tap **+**
beside the message box to attach up to four items to a new thread.
If the computer is away, a queued start waits on this phone for that computer.
Reopening an unchanged draft and retrying after a lost reply uses the original
request and thread IDs. Changing the draft or destination starts a new request.

Inside a thread, pending questions and approvals appear above the composer,
oldest first. Use the arrows or swipe horizontally to roll through requests in
any order without answering them first. When a single question is open, type
or dictate your answer in the bottom box. Send submits it with any selected
options. When the keyboard is open, tap **Options** to see the full card.
To send just a choice, tap **Answer**. Tap the card header to switch
back to your message and attachments. Reopen it to continue your answer.
Batches keep their own fields. Approvals always require **Allow** or **Deny**.

For a single question, open **Needs you** for **Snooze** and **Don’t answer**.
**Snooze** defers a question on this phone for
1 hour, 3 hours, or until tomorrow morning without dismissing it, and keeps it
accessible under **Snoozed**. **Explain** asks for clarification in the thread
and leaves the question open. **Don’t answer** dismisses it on supported
computers. Stop is available during a running turn on a connected computer.

## What a thread offers

- **Read code.** Choose **Wrap** for long lines or **Expand** for a full-screen view.
  Copy keeps the original line breaks.
- **Find and revisit messages.** Choose **Find in thread** to search the loaded
  conversation. The field fills the header. Tap × to clear the query and return
  to the thread controls. Choose **Load earlier history** in the thread menu to search
  farther back. Drag the handle at the edge to jump between your turns.
  Select text and choose **Quote in chat** to append the message to your draft
  without sending it. A pending answer stays separate.
- **Inspect work.** Tap the work summary to open or close the group. Tap
  **Explored** to see individual reads and searches. Expand a command for its
  output or use **Cancel this call** to stop only that tool. Press and hold
  the summary to open the full step history, raw arguments and edit results.
- **Open related work.** Tap the plan progress or pull request above the
  conversation for details. If the thread has several open pull requests, tap
  the count and use the arrows to move between them. **Plans & Briefs** in
  the thread menu opens that computer’s documents without switching tabs.
- **Dictate a draft.** Tap the microphone, speak, then tap the checkmark. Or
  hold the microphone as you speak and release to finish. Slide toward the text or tap
  **Cancel dictation** to discard it. Check the text before tapping **Send**.
  **Stop** still interrupts the running turn, not the dictation. The microphone
  appears on Android 12 or later with on-device speech recognition. Audio stays
  on the phone. River Pilot asks for microphone access only when you dictate.
- **Send joins the running turn.** A message sent while the thread works
  reaches the agent at its next model call, as Enter does on the desktop, and
  on an idle thread it starts a turn. To start the next turn instead, hold
  **Send** while a turn is running and choose the queue option. If the computer
  loses `queueAfterTurn` support, Android keeps that choice rather than sending
  the message into the running turn. A live steer that the computer does not confirm
  shows as not sent with Retry, and the phone never sends it again on its own.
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
- **Attach files.** Tap **+** beside the message box and choose **Photos**
  for pictures and videos or **Files** for the system file picker. **Paste image**
  appears when the clipboard offers an image. Each file, up to 8 MiB, goes to
  the computer when you pick it. The computer must be connected and support
  attachments. Files go one at a time, each confirmed before the next, and a file
  picked while the computer is still reloading waits for it, up to 30 seconds.
  A file waits for the computer's answer as long as the connection lives; if
  the connection drops, the file fails with it and the next goes on the new
  connection, so two never wait on one connection together. A file the
  computer never answers on a connection that stays up holds the files after
  it; bringing the app back after a few seconds in the background replaces
  the connection and releases them. The message then
  names the file there: the agent gets a picture as a picture and any other
  file as a path it can read.
- **Open attachments.** Files sent with a reply appear below it, even when the
  message has no link. Tap a tile to open its preview. Pictures already shown
  inline do not get a second tile.
- **Pictures show.** A picture attached to a message, or one a reply names
  with `![…](path)`, is read from the thread's computer when it scrolls into
  view. A path in a reply starts in the thread's working folder. A tap shows
  the picture whole. A picture on the web is a link, and an SVG shows by its
  name. A retired thread the computer lists by its title alone has no working
  folder here, so a picture named by a relative path shows as its description.
- **Model.** The model's name by the message box, and **Model…** in the thread's
  menu, open one sheet on a computer that advertises `modelSettings`. It lists the
  pinned models, then the recent ones, or **Suggested** when the default and the
  newest fill the list. Under them are the current model's effort and context
  window, sent as one change when the sheet closes. **More models** has every
  model by provider, a search, and the stars that pin. A retired thread the
  computer lists by its title alone has no **Model…**: its settings are not
  known here.
- **Force stop asks how much to end.** **Force stop…** in the thread's menu
  ends the agent's session, or that and every process its tools left running.
- **Cancel one tool call.** The steps of a running line offer **Cancel this
  call** on a call that has not ended. The turn goes on.
- **Resume and Dismiss.** A thread that lost its connection mid-turn offers
  **Resume**, which starts the recovery turn the desktop's Resume starts. A
  thread that stopped on an error offers **Dismiss**, which clears the error
  and leaves the thread idle. The conversation shows what the computer said of
  the error, with **Show all** when it is long. A start the computer refuses
  shows its reason too.
- **Alerts.** An alert the computer raised on a thread shows at the end of its
  conversation until you dismiss it there or on the desktop.

## Across threads

The sidebar menu also offers these actions:

- **Needs you** lists open requests by priority, oldest first within each
  priority. Filter by questions, approvals, pull requests or actions. Open a
  request to see its context, review the thread or respond. A decision and its
  question appear together and count once. **Done** resolves an action. **Dismiss**
  removes an item from the open count without completing it. To put it back,
  expand **Dismissed** below the open requests and tap **Restore**. The desktop
  and phone share these changes. Settle memory proposals on the desktop.
- **Stop all threads…** stops every running turn and pauses every persistent
  thread on the computer shown and the hosts linked to it, after a
  confirmation.
- **Resume stopped threads** releases what Stop all paused.

## Interface sizing

At 840 dp or wider, drag the divider in **Threads** to resize the list beside
the conversation. On a separating fold, the divider follows the hinge if both
panes fit. Narrower windows show one screen at a time. Choosing another row
keeps the previous draft.

In **Settings → Appearance**, preview the palette and text size. Text size
scales relative to Android’s system setting. **Pure black** affects dark mode
only.

## Settings

- **Paired computers & VMs** lists each computer and its status. Tap a computer
  to check its connection, last sync and active threads without changing the
  computer filter. On a paired computer, expand **GitHub** for details or check
  **Usage** when supported. Tap **Forget computer…** and confirm to remove the
  pairing. If you reach a computer through another one, **Connect directly**
  appears when available.
- **Add computer** starts pairing. **Reconnect all** retries all paired computers.
- **Preferences** groups **Appearance**, **Notifications** and **Storage & diagnostics**.
  Open **Appearance** to fold quiet threads or show **Needs you**.
  **Notifications** opens Android’s notification and badge controls.
  **Saved drafts** appears when there are drafts to recover or a scan to retry.
- In **Storage & diagnostics**, check the **Waiting to send** count before
  clearing saved conversations. Clearing the local cache keeps queued messages
  and paired computers. Copy the diagnostics report or reconnect here.
  Open **Connection details** for each computer’s
  address, connection path, encryption and last failure.

**About River Pilot** shows the version and build, licenses and, when configured,
**Privacy policy** and **Support**. Publishers can set `RIVER_PILOT_PRIVACY_URL`
and `RIVER_PILOT_SUPPORT_URL` to HTTPS pages. Without overrides, the build uses
the same publisher listing as iOS and omits links that have no destination.

Use the back arrow or Android Back to return to the previous screen.

Use the [iOS type roles and layout metrics](../ios/RiverPilot/Views/Theme.swift) as
the reference for new screens. The [Android theme](app/src/main/kotlin/ai/river/pilot/ui/Common.kt)
maps those roles to Material 3 Expressive with scalable text in `sp`.
The thread composer grows from one to six lines. Its Send and Stop actions
keep a touch target of at least 48 dp as the text grows.

## Install

On the phone, download
<https://github.com/riverai-org/river-pilot/releases/download/river-pilot-android/latest/river-pilot-android.apk>.
Open the file and allow your browser to install apps when Android asks.

Once installed, signed direct-download builds check `river-pilot-android/latest`
on launch and hourly while the app is in the foreground. Scheduled checks stop
when the app goes into the background or automatic checks are turned off;
returning to the app resumes the schedule. Failed checks retry with a delay of
15 minutes to four hours, respecting GitHub's retry instructions. **Settings →
About River Pilot → Updates → Check** checks immediately without waiting for
the automatic schedule. **Later** hides that version's banner; Settings can
still install it.

When a newer release is available, the app shows an update banner. Tap **Update** to download
the APK into private cache, verifies its SHA-256 against `SHA256SUMS` and its
signing certificate against the installed build, and hands it to Android's
`PackageInstaller` for a one-tap update confirmation. Development (`dev`) and
debug builds do not auto-update.

A phone whose policy blocks apps from outside the Play Store cannot install it.

Then pair it with your River Pilot ([docs/phones.md](../../docs/phones.md)). The phone
connects end to end encrypted, directly when it can and otherwise through a
relay. With relays set to **None**, it must reach your computer over the same
Wi-Fi, Tailscale or WireGuard. On the computer, click River Pilot's phone icon (or open Settings → Phones) and
choose **Pair a phone**. In the app, follow the welcome and toy desktop steps to
the full-screen scanner, or paste the link. A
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
`river-pilot-android/latest` at that release.

When that run ends, the **River Pilot Android latest APK** workflow gives the
`river-pilot-android/latest` page its own copy of the APK it names
(`scripts/android-latest-apk.sh`), so the install link,
`releases/download/river-pilot-android/latest/river-pilot-android.apk`, always
downloads the current APK. It uploads the new copy beside the old one and
renames it into place, so the link keeps working meanwhile. It runs `main`'s
script after every Android run, a `release-*` tag's on an older commit
included, and can be dispatched by hand; `SHA256SUMS` and the notes stay on
the numbered release.

The version code is the workflow's run number, so each release installs over the
one before. It is also the version the app shows in **Settings → About River Pilot → Version** and
Android shows in the app's info; a build from a checkout shows `dev`. A failed run can be run again: it keeps an APK it already published
and finishes the rest. Rerunning an older run publishes its release but does not
move `river-pilot-android/latest` back.

A release build carries `THIRD-PARTY-NOTICES.txt` as an asset, and
**Settings → About River Pilot → Third-party licenses** shows it; a debug build carries none, and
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

### Google Play

Build the separate `play` variant with the same signing variables:

```sh
scripts/android-release.sh <version-code> --play
```

The upload is `build/play/river-pilot-android.aab`. The script also builds
`build/play/river-pilot-android.apk` for the native-library, R8, notices and
signature checks, and verifies the bundle's signature and notices. It does not
upload or publish anything. The existing command without `--play` still builds
the GitHub APK under `build/release/`.

Google Play manages updates for this variant. **Settings → About River Pilot →
Updates → Open Google Play** opens this app's store listing, where Google shows
any update available to the user. If the Play Store app is unavailable, the
same listing opens in a browser; if neither can open, its address remains
available to copy. This action only opens when tapped and does not claim an
update is available before Google checks it. Its manifest has neither
`REQUEST_INSTALL_PACKAGES` nor the update-install receiver, and it does not
check GitHub or download APK updates. Pairing,
notifications, optional usage analytics and other application behavior stay the
same. Verify the update boundary and merged permissions with a versioned build
so the development-build gate cannot hide a regression:

```sh
./gradlew -PriverPilot.android.version.code=1 :app:testPlayUnitTest --tests ai.river.pilot.PlayDistributionTest
```

The package stays `ai.river.pilot`. Choose a version code greater than any
version already distributed to the same users; GitHub currently uses workflow
run numbers. Keep the version sequence coordinated across both channels. To
allow existing GitHub installations to update through Play, enroll Play App
Signing with the existing app-signing key and confirm the certificate matches
the published APK. A new app-signing key would require users to reinstall and
is a separate migration decision. An upload key and Play's app-signing key
serve different purposes; do not replace the existing release key merely to
create the Play app.

Before submitting, complete the Play listing and declarations using Android
screenshots and the actual build's analytics configuration.

Open `river-pilot://pair?demo` to enter the synthetic sample. The welcome screen
offers computer pairing; sample entry is available to anyone with the demo link.
No account, credentials, computer, or network connection is needed. The sample
uses the regular Android screens with invented threads,
questions, approvals, plans, briefs and pull requests. Messages, approvals,
builds and merges only change the in-memory sample computer; they run no real
commands. The sample never reports analytics, checks for APK updates or sends
notifications. Links in sample content cannot open external pages. Configured
Privacy policy and Support controls on the welcome screen and in Settings →
About open the publisher's pages only when tapped, including in sample mode.

The **Sample data** bar offers **Reset**, **Exit**, and **Connect**. Reset starts
fresh; Exit returns to the user's existing computers; Connect opens the normal
pairing flow. Sample preferences stay in memory and drafts/caches use a separate
disposable directory. Leaving removes that directory, and it is never restored
into a new sample. A real pairing link exits the sample and opens the usual
confirmation. The sample's link is also accepted by the pairing screen's link
field and QR scanner.

For Google Play app access instructions, reviewers can open the demo link, or
choose **Connect your computer** → **I see the code** → **Paste a link instead**,
enter `river-pilot://pair?demo`, and tap **Connect**. If camera access is unavailable,
the link field is shown directly. Then use the Threads, Docs and Pull Requests
tabs. Reviewers can answer the question in
**Captain: Rapids**, approve or deny the request in **Uploads that time out**,
send a message and create a thread. There is no login or expiring access code.

Once the reviewed workflow is on the public repository's `main`, build a signed
bundle using its existing protected signing secrets:

```sh
gh workflow run river-pilot-android.yml --repo riverai-org/river-pilot --ref main -f play_bundle=true
```

Download `river-pilot-google-play-<run-number>` from that run. This mode uploads
an artifact without publishing a GitHub release or moving the APK update pointer.

If Play asks to verify the existing package, copy its ownership snippet and
eligible signing-certificate SHA-256 into a separate dispatch:

```sh
gh workflow run river-pilot-android.yml --repo riverai-org/river-pilot --ref main \
  -f ownership_snippet='<snippet from Play>' -f ownership_certificate='<eligible SHA-256>'
```

Leave `release` and `play_bundle` false. Download the one-day
`river-pilot-package-ownership` artifact and upload its inert APK in Play's
ownership flow. It uses the existing key and does not build or publish the app.
An existing release APK, or an APK signed with a new or debug key, does not prove
ownership of this challenge. Keep the snippet and keys out of source control.

To enroll the existing signing identity in Play App Signing, use the dedicated
export mode on reviewed public `main`:

```sh
gh workflow run river-pilot-android.yml --repo riverai-org/river-pilot --ref main \
  -f export_play_signing_key=true
```

Leave all other dispatch inputs empty or false. This job uses the existing
`mobile-release` secrets and Google's PEPK tool to produce only
`river-pilot-google-play-encrypted-signing-key`, retained for one day. Download
the artifact and upload its contained `google-play-encrypted-signing-key.zip`
in this app's Play App Signing import flow. A browser download wraps that file
in an outer artifact ZIP, which must be extracted first. The inner archive
contains the Google-encrypted private key and its public certificate;
the keystore and its passwords are never workflow artifacts. The job does not
build or publish an app, rotate a key, or change existing signing secrets.

The recipient public key and its SHA-256, the PEPK download SHA-256, and the
existing signing certificate SHA-256 are pinned beside
`scripts/android-play-signing-key-export.py`. They must be taken from the app's
authenticated Play Console import instructions and reviewed before use. The
workflow accepts no recipient override. A changed recipient, tool or signing
certificate fails before an export artifact is produced. Passwords reach the
official PEPK implementation inside its JVM rather than through process
arguments; temporary keystore files and tool output remain private to the job.

The committed RSA-3072 recipient was downloaded on 2027-01-01 from the
authenticated Play Console **App signing → Provide a copy of your app signing
key → Download encryption public key** flow. The PEM retains the original LF
line endings and public-key bytes. The original download's
SHA-256 was
`68171b09ba73ba1ccb6594ccc73ee09884a9a78b6afe0263b97d86c045602421`;
the DER public-key SHA-256 is
`519905aca81d075ed068f202f64b68323c73645d187ebc1b63914d7184fc8c71`.
The policy pins the committed PEM bytes. Any replacement must be retrieved
from this authenticated flow and reviewed together with its updated pin.

After Google accepts the import, compare the app-signing certificate shown in
Play Console with the published APK's certificate before rolling out a release.
Retain the existing protected CI key for uploads and non-Play distribution.

### Usage reporting

Signed, versioned releases use the same `RIVER_PILOT_MIXPANEL_TOKEN` as iOS
and desktop. Like iOS, a configured release reports [usage](../../docs/privacy.md#mobile-usage-events)
automatically, with no prompt or switch. Debug, Lab, unsigned and unconfigured
builds do not report. See [release settings](../../docs/releasing.md#build-time-settings).

## Android UI Lab

Preview real screens with synthetic data and no pairing. Select **lab** for `:app`
in Android Studio's Build Variants panel, or build from `apps/android` with the
[checkout prerequisites](#from-a-checkout):

```sh
. scripts/env.sh
./gradlew :app:assembleLab :app:testLabUnitTest :app:lintLab
```

The APK is `app/build/outputs/apk/lab/app-lab.apk`. River Pilot Lab
(`ai.river.pilot.lab`) has its own launcher, plain application and sandbox.
It requests no permissions. It does not start the production model, sync,
notifications or updater. Camera, speech, files, network and host operations
use local examples. **Copy scene** copies only the ID and display settings.
The only preference written to disk is the set of favorite IDs.

### Review a scene

Open [LabPreviews.kt](app/src/lab/kotlin/ai/river/pilot/lab/LabPreviews.kt)
for light/dark, narrow, large-type and split examples. In that directory,
open a feature's `*Previews.kt` in Design or Split view. Each parameter provider
loads at most seven states. The files are grouped by what you want to inspect:

| Files (before `Previews.kt`) | Example IDs |
| --- | --- |
| Setup, Settings, Offline | `scanner`, `update-available`, `offline-chat` |
| Threads, Inbox | `threads`, `warp-edit`, `review-pr` |
| Conversation, Questions, Running | `chat`, `question-choice`, `queue-edit` |
| NewWork, Search | `browse-child`, `search-docs` |
| Docs, PullRequests | `brief`, `build-confirm`, `check-search`, `merge-rebase` |
| Components | `thread-row`, `component-palette`, `component-attachments` |

In the interactive Lab, search for **question**, open **Waiting for an answer**,
choose an option, then tap the scene ID to change the font to 150% and the mode
to Dark. **Done** keeps your choice; **Reset scene** restores the initial state.
Use the arrows to step through filtered results. Back closes the current overlay
or exits full screen before returning to the catalog. For a state that starts
with a modal window, set **Display** from the catalog before opening it.
On a separately provisioned test device, append the arguments from **Copy scene**
to `adb shell am start -n ai.river.pilot.lab/ai.river.pilot.lab.LabActivity`,
for example `--es scene question-choice --es mode Dark --ei font 150`.

Studio's static renderer may not show a separate dialog, popup or sheet window.
Check these in the Lab or the all-window captures. Viewport presets scale the
scene, not native windows. RTL changes layout direction; long text substitutes
longer fixture labels, not a translation of the app. Neither replaces device
checks for real keyboard behavior, insets or accessibility services.

### Capture and compare offline

From `apps/android`, choose a **new** output directory per run. The native
Robolectric runner uses API 35 at 2× density. It waits for each scene's ready
control and writes PNGs plus `manifest.json`. No device or baseline update runs
as part of the normal checks.

```sh
scripts/lab-capture.sh app/build/before smoke
scripts/lab-capture.sh app/build/after smoke
python3 scripts/lab-report.py app/build/after --before app/build/before --output app/build/review
scripts/lab-capture.sh app/build/reference baseline sweep
scripts/lab-capture.sh app/build/extra extras light
scripts/lab-capture.sh app/build/reflow 'Docs & briefs' large
scripts/lab-capture.sh app/build/stress threads,chat,question-choice stress
```

Open `app/build/review/index.html` locally. Use **Light / dark** or
**Before / after**, filter by ID or group and enlarge a pair to compare it at
the same zoom. Optional `--ios DIR` takes a directory with `comparison.csv`
and the originals it names. A flat folder of PNGs has only unverified filename
matches. Missing captures stay visible in the report.

The first argument after the output selects an ID, comma-separated IDs, group,
`smoke` (one per section), `baseline`, `extras` or `all`. The second selects
`light`, `dark`, `reference` (both, the default), `large` (150%), `wide`
(1,100 × 874 dp), `stress` or `sweep`. The [baseline index](app/src/testLab/resources/baseline.tsv)
maps 143 IDs one to one to the original states. Its `large` and `wide` columns
add 47 and 26 frames to the 286 phone renders in `baseline sweep`.

### Add a state

1. Add the stable ID, title and group to [SceneCatalog.kt](app/src/lab/kotlin/ai/river/pilot/lab/SceneCatalog.kt).
   Keep the historical baseline index unchanged for additions.
2. Initialize the state in the corresponding `*Scene.kt` using `lab/fixtures`.
   Reuse production content, keep side effects in the production route and
   handle every Lab action locally. Return a visible state-specific semantic tag
   from the feature's readiness function. Reset and navigation dispose the scene.
3. Add a parameter provider to the feature preview if the last group is full.
   Test an interaction in `src/testLab`, run the Lab checks above and capture
   the new ID. Keep screenshots and generated reports out of source control.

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
`scripts/android-publish.sh`, `scripts/android-latest-apk.sh`, `scripts/check-notices.sh`,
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

- **Local notifications.** Turn on alerts in **Settings → Notifications** to hear
  about new requests and finished replies while the app is in the background.
  Choose either category independently. In a thread’s menu, **Mute** silences
  both and **Always notify** also covers turns that end without a reply. Neither
  overrides the main switch or Android permissions. The first check establishes
  a baseline without alerting you. Android decides when to check directly paired
  computers, so alerts can arrive late or not at all. Notifications show no
  message text. Tap one to open the thread after the app verifies it with its
  computer. No push service is involved.
- **Hub copies.** A paired computer can show a copy of an away computer’s
  threads. The copy may be out of date. You can read it, but it cannot accept
  actions or confirm delivery.
- **Conversation.** Foreground assistant prose appears in transcript order.
  Tool calls, reasoning and background items fold into the working row.
- **A turn reads as the desktop draws it.** The reply that ends a turn's work
  stands apart from the progress notes before it, under a rule. A
  `notify_user` message that answers what the user typed while the thread
  worked (the host's `answers` field) is a card labelled Answer; when other
  messages lie between the two it quotes the question, and the question shows
  "Answered". A tap on either shows the other. A run of work is one line that says
  what it did, with its time and any failed commands, in the desktop's words. A
  compact run supplied by the computer has its steps read before it is scrolled
  to, up to 20 rows away. A thread that opens waits up to a second for the words
  of its first screen; after that, a line not read yet shows its step count and
  changes to the words. While the turn runs, the line
  names the current step with a clock. A run of one step opens straight to what
  it did. Tap a tool to read each named argument and its output.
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
  computers (**Settings → Add computer**) and keeps all paired
  computers connected simultaneously in the foreground, multiplexing them into
  **Threads**, **Needs you**, **Pull Requests**, and **Search**. Forgetting a
  computer removes only that pairing and its cached previews.
- **Opening Threads.** On a cold launch from the app icon, a paired phone can
  hold the splash for up to 400 ms while the sidebar loads. Home shows saved
  threads even when the computer is offline. Without a saved list, it shows
  placeholder rows while connecting. The initial offline notice waits for the
  same eight seconds as the header. Switching computers ends that grace period.
- **Back from the background.** Android may freeze the app or block background
  sockets via its `APP_BACKGROUND` firewall. After 15 seconds in the background
  (unless a pairing confirmation is awaiting Allow), the app pauses settled
  connections and releases idle Iroh endpoints. Returning to the foreground
  resumes all paired computers; after more than 5 seconds away the app replaces
  stale sockets and loads every desktop again, without waiting for a missing
  pong. If there is no socket, it starts a new connection attempt in place of
  one left from the background, and the next retry follows after 0.5 seconds:
  the failures of the background attempts do not lengthen it.
- **A thread says whether it is current.** The thread title shows connection
  progress underneath it as soon as the phone starts connecting or reconnecting.
  In an open conversation, a thin line above the messages shows sync activity
  without moving the text. It briefly turns green on success. Home and the other
  tabs show activity around the computer icon instead. The connection dot still
  waits 8 seconds before showing an outage. Tap the offline notice for help.
- **Pull up to refresh.** Dragging up past the newest message reloads the
  thread's desktop and checks the connection, once per drag. A check already
  running is left to finish.
- **Why River Pilot is unreachable.** The message names the step that failed: the
  name did not resolve, there is no route, or River Pilot did not answer in time.
  **Storage & diagnostics → Connection details** shows when it failed.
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
  same command; it waits there for the next upgrade. Explicit after-turn sends
  and messages behind them in that thread use `outbox-3.json` so older builds
  cannot send them out of order.
- **Android 8.0 (API 26) or newer.**
