# Building River Pilot

Everything builds from this repository alone: the Rust crates with Cargo,
the desktop frontend with pnpm, and the phone apps with Xcode and Gradle.
The Rust toolchain is pinned in `rust-toolchain.toml`; rustup installs it on
first use.

Building from source and running the checks and tests below need none of
the project's signing keys, CI secrets or hosted accounts: a build from a
clean checkout is unsigned, and the tests run against fixture providers.
Opt-in live-provider tests use model access you configure yourself, and
installing a published build (as in [Moving to a signed
build](#moving-to-a-signed-build)) downloads directly over HTTPS with no
GitHub CLI required. Only
release signing and notarization (**Validate only** included) and
publishing the phone apps use the project's credentials, which the
repository's `release` and `mobile-release` environments hold ([Releasing
River Pilot](releasing.md)).

## Prerequisites

| For | You need |
| --- | --- |
| Every Rust crate | rustup |
| The desktop frontend | Node 22 or newer (CI uses the version in `.nvmrc`); pnpm comes from `apps/desktop/package.json` (`packageManager`) through `npx` |
| The desktop app on Linux | WebKitGTK 4.1 and the other Tauri prerequisites: `sudo apt-get install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev build-essential file` |
| The desktop app on macOS | Xcode's command line tools, on Apple silicon |
| Linux daemons from any host | [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild) and Zig on `PATH`, or [uv](https://docs.astral.sh/uv/), through which `scripts/build-linux-assets.sh` runs pinned versions of both |
| Release builds' third-party notices | Python 3.9 or newer, curl, and the desktop frontend's packages (`scripts/third-party-notices.py` downloads its pinned cargo-about itself when it does not have it) |
| iOS | Xcode 27 on a Mac (`apps/ios/README.md`) |
| Android | JDK 21 and the Android SDK (`apps/android/README.md`) |

## Build-time settings

A plain build offers no sign-in to a vendor's own account: no ChatGPT sign-in,
only API keys, local servers and OAuth sign-ins of your own.
`RIVER_PILOT_PROVIDER_SIGNIN=openai` in the environment or in a gitignored
`.env.local` at the repository root builds ChatGPT sign-in in
(`docs/releasing.md`, "Build-time settings"). The native desktop scenarios
build with it unless the variable is set.

## Checks and tests

From the repository root (CI runs the Rust checks and tests with
`RIVER_PILOT_PROVIDER_SIGNIN=openai`, and lints a build without it too):

```sh
cargo fmt --all --check
cargo sort --workspace --check      # cargo install cargo-sort
cargo clippy --workspace --all-targets --all-features -- -D warnings
scripts/check-macos.sh              # the same lint for macOS, from any host
cargo test --workspace --all-features   # CI runs these under cargo-nextest (below)
python3 scripts/test_build_metadata.py
python3 scripts/test_distribution.py
python3 scripts/test_third_party_notices.py
python3 scripts/test_spawn_lint.py  # clippy.toml refuses raw spawns (after cargo fetch)
```

CI runs the Rust tests with [cargo-nextest](https://nexte.st), each test in a
process of its own, as many at once as the runner has cores:
`cargo nextest run --workspace --all-features`, then
`cargo test --workspace --all-features --doc` for the doc tests, which nextest
does not run. So a test must pass alone: one that counts on another test in
the same process having run first passes under `cargo test` and fails there.

From `apps/desktop` (`pnpm` stands for `npx --yes pnpm@<packageManager version>`
if pnpm is not installed):

```sh
pnpm install --frozen-lockfile
pnpm run check
pnpm test
pnpm run test:desktop        # native scenarios, below
```

### Native desktop scenarios

Run `pnpm run test:desktop` from `apps/desktop` for the fixture-backed suite, or
append `-- --spec tests/thread-fork.e2e.mjs` for one scenario. Each spec gets a
new app, provider, database, HOME, Git configuration, workspace, and forge,
in a `river-pilot-desktop-*` directory under the system temp directory. Its daemons
and window call their machine `devbox`: under `RIVER_PILOT_TEST_MODE=1`,
`RIVER_PILOT_TEST_HOST_NAME` replaces the name a machine shows, so no screenshot
carries the name of the machine that took it. Every daemon the scenario
starts gets it, one on a throwaway ssh host in its sealed session included:
`DAEMON_TEST_VARIABLES` in `apps/desktop/scripts/scenario-env.mjs` lists the
test variables that cross into them. Only builds that read the variable do
this: an older daemon a scenario runs instead
(`RIVER_PILOT_TEST_HUB_DAEMON`, `RIVER_PILOT_TEST_PEER_DAEMON`, the upgrade scenario's
released builds) still shows the machine's own name. Outside a test run the
variable does nothing, and it never changes how a build tells this machine
from another. A scenario that passes removes its directory; a failing one
keeps it and prints its path.
Scenarios run `RIVER_PILOT_TEST_JOBS` at a time (default: 2) as background apps;
the latency-budget scenarios run alone afterwards. `RIVER_PILOT_TEST_SHARD=i/n`
runs the i-th of n shards; specs are dealt to the lightest shard in
descending order of their expected duration (`SCENARIO_SECONDS`, measured
serial times; unlisted specs count as 5 s). Each scenario's output is printed
when it finishes and kept as `scenario.log` next to its WebDriver logs and
failure screenshots under `test-results/`. The runner runs every scenario and
lists the failures at the end. Startup variants run via
`pnpm run test:startup`; live-provider smoke tests remain opt-in.

Pending-operation tests hold fixture requests until the test releases them;
assertions on completed replies wait for completion, not the first streamed
text.

### macOS from Linux

No pull request runs on a Mac, so CI's **macOS check** lints the workspace
for `aarch64-apple-darwin` from Linux with `scripts/check-macos.sh`. Off a
Mac it needs [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild)
and Zig on `PATH`, or [uv](https://docs.astral.sh/uv/), as the Linux daemon
build does. Zig compiles the dependencies' C for macOS against the macOS libc
headers it bundles. Objective-C needs Apple's SDK, so the crates that compile
it skip it there (`DOCS_RS=1`, as on docs.rs). It catches code that only
macOS fails to compile or lint, such as an import used only under a Linux
`cfg`. It links nothing and runs no tests, and build scripts and procedural
macros still compile for the Linux host: macOS builds and tests run on a Mac.

### Audits

CI's Audit workflow (`.github/workflows/audit.yml`) checks the licenses and
sources of the dependencies and their known security advisories, scans the
commits for secrets, and validates the Android Gradle wrapper. To run the
same audits locally, install
[cargo-deny](https://github.com/EmbarkStudios/cargo-deny) 0.22.0 and
[gitleaks](https://github.com/gitleaks/gitleaks) 8.30.1 (the versions CI
pins), then, from the repository root:

```sh
cargo deny --locked check licenses sources bans    # what deny.toml allows
cargo deny --locked check advisories               # known RustSec advisories
scripts/scan-secrets.sh origin/main HEAD           # this branch's commits
scripts/scan-secrets.sh HEAD                       # all history
python3 scripts/test_scan_secrets.py               # the scan and .gitleaks.toml
```

and from `apps/desktop`, after `pnpm install`:

```sh
pnpm licenses list --prod --json | node scripts/check-licenses.mjs
```

The Gradle wrapper check runs in CI only. To check by hand, compare
`sha256sum apps/android/gradle/wrapper/gradle-wrapper.jar` with the wrapper
checksums Gradle publishes at <https://gradle.org/release-checksums/>.

A new Rust license joins `deny.toml` and a new npm license joins
`apps/desktop/scripts/check-licenses.mjs` only after a review. A test
fixture or public key that gitleaks takes for a secret is allowed in
`.gitleaks.toml` by rule and path, with the reason; never by a pattern that
would hide a real secret. A newly published advisory fails
`cargo deny check advisories` with no change to the code, so CI runs it as
its own check, `Rust advisories`. Fix a failure by upgrading the crate;
when no fixed release exists, ignore that advisory's ID in `deny.toml`, with
the reason and what lifts it.

## The desktop app

- Development: `just setup`, then `just dev` (or `just install-cli` for a
  `river-pilot` launcher on a development bundle). See
  [Install from source](#install-from-source).
- Release `River Pilot.app` on an Apple silicon Mac, unsigned, laid out as
  `scripts/release.sh` signs it: `scripts/build-macos-app.sh <out-dir>`. It also
  builds the Linux assets below, which the app bundles for `river-pilot daemon
  install`.
- Linux bundle: from `apps/desktop`, `pnpm run build`, then
  `pnpm exec tauri build --bundles deb` (or `appimage`). These packages are
  for development and tests; releases ship the Linux desktop as a signed
  bundle that `scripts/linux-bundle.sh` packages
  ([How builds are published](releasing.md#how-builds-are-published)).

## Install from source

```sh
just install-cli
```

This uses Cargo to build a development bundle and writes a `river-pilot` launcher to
`~/.local/bin` that runs it, logging to `~/.local/state/river-pilot/launch.log`.
`just desktop`, `just daemon`, and the native test runners also use Cargo.
Daemon builds cross-compile for Linux with `cargo-zigbuild` and Zig, which
must be on `PATH` ([Prerequisites](#prerequisites)); the first build installs the Rust
target libraries. Native tests use a separate
`river-pilot-desktop-tests` directory under Cargo's target directory and bypass
`rustc-wrapper` so host compiler caches cannot reuse the wrong test
configuration.

Source builds report version `0.0.0-dev`, use a blue **DEV** Dock icon, and do
not take release updates. Published releases keep the black icon.

`river-pilot .` from that launcher opens the source build's window as one more client
of the installed River Pilot's daemon, the one its login agent runs
(`~/Library/LaunchAgents/ai.river.pilot.daemon.plist`): the same threads,
settings, hosts and store. It never starts, stops or replaces that daemon.
`river-pilot daemon …` and `river-pilot move …` run the installed binary, and the window
reads `~/.config/river-pilot`, as that daemon does. The window keeps its own drafts,
pane layout, unsent answers and other webview storage in
`~/.local/share/river-pilot-attached`, apart from both the installed app's and the
dev daemon's: two WebKit processes and two frontend versions must not share one
storage folder, and work queued for one daemon must not reach the other. The
launcher warns on stderr when the source build has commits the installed
daemon's build lacks: calls that daemon does not know fail.
`river-pilot --dev-daemon .` (or `RIVER_PILOT_DEV_DAEMON=1`) runs the source build's own
daemon and `river-pilot-dev` state instead, as a Mac with no installed River Pilot does.
A dev window already running on one daemon is not moved to the other: the
launcher refuses and asks you to quit it first.

### On Linux

The desktop app also builds and runs on Linux (x86_64 or aarch64) from source.
It is the same Tauri app, frontend and core; only the platform layer differs.
Install the WebKitGTK build dependencies once (Ubuntu 24.04 names):

```sh
sudo apt-get install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev
just install-cli
river-pilot .
```

`just desktop` builds the bare `river-pilot` binary (`--no-bundle`) instead of
`River Pilot.app`, and `just app-path` prints it. The `river-pilot` launcher attaches the
window to the daemon `river-pilot-installer install --daemon` runs
(`~/.local/share/river-pilot/daemon/current/river-pilot-daemon`, under the
`river-pilot-daemon.service` user unit), with `~/.config/river-pilot` and the window's own
storage in `~/.local/share/river-pilot-attached`, as on a Mac. With no installed
daemon, or with `--dev-daemon`, it runs the source build's own daemon and
`river-pilot-dev` state. With the installed daemon,
`river-pilot daemon run|start|stop|status|attach|link`, `river-pilot daemon send` and
`river-pilot daemon cli` run the installed `river-pilot-daemon`;
commands that name another host, such as `river-pilot daemon install <host>`, run
the source build, which uploads the daemon builds `just desktop`
cross-compiled (named in `RIVER_PILOT_DAEMON_DIR`). A dev window already running on
one daemon is not moved to the other: the launcher refuses, as on a Mac.

If the window does not appear and the log says "Could not create GBM EGL
display", WebKitGTK's DMA-BUF renderer failed to start, as it does with some GPU
drivers, in VMs and over remote desktops. Start River Pilot with
`WEBKIT_DISABLE_DMABUF_RENDERER=1` (and, if that is not enough,
`WEBKIT_DISABLE_COMPOSITING_MODE=1`).

Linux uses the system's window decorations, so the title bar keeps no room for
macOS's window controls, and shortcuts show `Ctrl` where macOS shows `⌘`.
Notifications go through the desktop's notification server; their sound names
the freedesktop sound theme (`/usr/share/sounds/freedesktop/stereo`), and a
macOS sound name a Mac's daemon sends plays `message-new-instant`. Settings
previews those sounds with `paplay`. The Dock badge has no equivalent on most
Linux desktops and is not shown there. Signed builds install and update as
described in [The Linux desktop](install.md#the-linux-desktop).

### Moving to a signed build

To move from a source build to automatic main updates, quit River Pilot and install
the signed Main build once:

```sh
curl -fsSL https://raw.githubusercontent.com/riverai-org/river-pilot/main/install.sh \
  | RIVER_PILOT_CHANNEL=main sh
```

Launch `/Applications/River Pilot.app`. Main builds default to the Main update channel.
If you previously selected Release, choose **Main** under **Update channel** in
the update dialog. River Pilot saves that choice for later updates. A development build
cannot install an update in place.

## Developing against a host

```sh
just dev-remote vm-ada          # cross-compile, install by hash, restart the daemon there
just dev-remote-native vm-ada   # build on the host from its checkout of this branch instead
just dev-both vm-ada            # the Mac app (just install-cli) and the daemon together
just dev-release vm-ada         # back to the channel's published daemon
```

`dev-remote` runs `just daemon` and `river-pilot daemon install`, then pins the
host's auto-updater (`river-pilot-installer disable --daemon`) so the hourly
heal does not swap the published build back in under you; `dev-release`
unpins and heals. Restarting the daemon interrupts running turns, so the
recipe shows how many are running and asks first (`--yes` skips the
question). `just dev-remote vm-ada --data ~/river-pilot-e2e` starts a second,
isolated daemon under that directory (its own store, socket, log, and
config) and prints the `[[hosts]]` entry that reaches it, for trying a
change against a real host without touching the daemon you work in.
`RIVER_PILOT_HUB_COMMAND` (a JSON array) makes the app open its session with
that program's stdio instead of the socket and start no daemon. An invalid
command fails rather than falling back to the local daemon. The desktop tests
use it for a fault-injecting proxy, and the `just install-cli` launcher uses it
to attach a source build's window to the installed daemon. The shipped Linux
window also uses it for the local systemd daemon and retains normal updates.

Set `RIVER_PILOT_CLIENT_ONLY=1` as well for an isolated client window: it does not
record installer health, adopt its app bundle, read or change the local
installer state, check for updates, or install one, and it is bound to no
daemon on this computer, so deleting local history or restarting a daemon
never reaches the one it links to. The flag is enabled by its presence; unset
it for ordinary local installation ownership. It requires
`RIVER_PILOT_HUB_COMMAND`, and a missing or invalid command fails closed.

### Connecting to a shared daemon over SSH

Add the shared daemon's SSH destination (such as `user@shared-host`) in
**Settings → Hosts** like any other host. When the remote daemon
has `shared-daemon.toml` with `enabled = true`, the handshake detects shared
mode automatically and connects one-way in your main River Pilot window: the shared
daemon's threads replicate into your window and can be steered there, while your
personal threads are never pushed up, inbound reverse calls and `river-pilot exec`
from the shared host are rejected, and unsolicited `open_path` / `open_url`
callbacks are dropped. Tailscale SSH is no longer a separate transport option;
connect over ordinary `ssh` (configured in `~/.ssh/config` or via Tailscale SSH
on the host).

#### Standalone isolated client window (CLI/manual)

For a standalone client-only window launched directly from a shell (or to open
drafts from a previous `~/.local/share/river-pilot-shared-clients/v1/<key>/data`
profile by setting `RIVER_PILOT_DATA_DIR` to that `data` folder):

A client-only window can control an already-running daemon over SSH without
linking either machine's personal daemon. This grants the shared Unix account's
full River Pilot authority, not a limited collaborator role. Use it only among people
who trust one another with that account, its files, credentials, and agents.

Use an app build containing the client-only updater guards above. Keep a
separate copy of the app: the personal app's installer can otherwise close all
processes running its executable when it updates. On macOS, copy a compatible
build once, while the destination is not running:

```sh
mkdir -p "$HOME/Applications"
ditto /Applications/River Pilot.app "$HOME/Applications/River Pilot Shared.app"
```

After verifying the SSH host key and access in a terminal, launch the copied
**executable**, not `open -a` or the `river-pilot` shell launcher. Replace the SSH
destination and the server binary/config/data paths with those of the shared
service. The remote environment must select the same directories as that
service; `link` does not start it.

```sh
umask 077
client="$HOME/.local/share/river-pilot-clients/shared-host"
mkdir -p "$client/data" "$client/config" "$client/state"
RIVER_PILOT_CLI=1 \
RIVER_PILOT_CLIENT_ONLY=1 \
RIVER_PILOT_DATA_DIR="$client/data" \
RIVER_PILOT_CONFIG_DIR="$client/config" \
XDG_STATE_HOME="$client/state" \
RIVER_PILOT_HUB_COMMAND='["/usr/bin/ssh","-T","-o","BatchMode=yes","-o","ForwardAgent=no","-o","ClearAllForwardings=yes","-o","ControlPath=none","-o","ServerAliveInterval=30","-o","ServerAliveCountMax=3","shared@shared-host","env","RIVER_PILOT_DATA_DIR=/home/shared/.local/share/river-pilot","RIVER_PILOT_CONFIG_DIR=/home/shared/.config/river-pilot","/home/shared/.local/share/river-pilot/daemon/current/river-pilot-daemon","link"]' \
"$HOME/Applications/River Pilot Shared.app/Contents/MacOS/river-pilot"
```

On Linux, use the same environment with a separate bundle's absolute `river-pilot`
executable. Do not reuse a profile for another daemon or open it twice: local
drafts and queued submissions belong to the daemon that profile controls.
`RIVER_PILOT_DATA_DIR` bypasses the ordinary single-instance window handoff and keeps
the webview, drafts, and outbox separate. `RIVER_PILOT_CONFIG_DIR` keeps local theme
and updater preferences separate. These paths are explicit launch
requirements; `RIVER_PILOT_HUB_COMMAND` alone does not isolate window storage. Do not
copy personal configuration or credentials into the profile. Do not add this
connection to either personal or shared `hosts.toml`.

The app opens **two SSH processes**, for control and data, each running
`river-pilot-daemon link`. Do not substitute legacy `attach`: it prepends the old
single-stream session marker instead of passing the split-link hello through.
The app's hello has no host identity or peer handler, so it creates no trusted
host link and uploads no personal daemon store. The window still receives and
caches shared content, sends its own edits and attachments, and receives
notifications. A URL the daemon asks a window to open (`open_url`) opens only
when one isolated shared-client window (`RIVER_PILOT_CLIENT_ONLY=1`) is the only
window attached, and goes to that window alone, never broadcast: with several
windows, or any window that is not isolated, the daemon refuses it, so one
member's request never opens a browser on another member's desktop. A
ChatGPT or provider sign-in started in Settings, in the browser or with a code,
is not an `open_url`: the window that asked opens the page itself, in any
window. Of these, only a ChatGPT sign-in an agent starts (the `chatgpt` tool)
goes through `open_url`, and so works only as above.

A daemon is shared when `shared-daemon.toml` beside `config.toml` says
`enabled = true`. A shared daemon says so in its hello, refuses trusted host
links in both directions, dials none of the hosts in `hosts.toml`, opens no
local path for any window (`open_path`), and sends `open_url` only as above.
A personal daemon that adds it as a host links to it one way, as a window
does ([Hosts](hosts.md#shared-daemons)). This
is still not a sandbox against a hostile shared daemon.

Each window has an independent navigation history and local drafts. All
windows can send, steer, stop, answer, or edit the same threads. Requests use
the ordinary shared queue; there is no editing lease or per-human permission
boundary. Every human action is recorded as `User`, not the authenticated SSH
person. A connection ID distinguishes sessions, not people. An operator prefix
in a message can help coordination, but is not authenticated audit evidence.
Coordinate ownership before conflicting edits, stops, or answers. Read/unread
state and notification focus are shared, not per-person inboxes. The app copy
also retains the same OS application identity; do not rely on independent
notification routing between it and the personal app.

Settings and model endpoints shown by the window belong to the shared daemon.
Token redaction in normal config replies is not access control: the shared
account can read files and run commands. ChatGPT sign-in/sign-out changes the
shared daemon's account, not a private per-window account. Update the copied
app and shared daemon separately, preserving protocol compatibility; the
client window cannot do this through its updater.

Until a compatible client build is available, use the SSH CLI instead. It
needs no desktop attachment or host link:

```sh
ssh -T shared@shared-host \
  env RIVER_PILOT_DATA_DIR=/home/shared/.local/share/river-pilot \
  RIVER_PILOT_CONFIG_DIR=/home/shared/.config/river-pilot \
  /home/shared/.local/share/river-pilot/daemon/current/river-pilot-daemon cli thread list
```

## The Linux daemon and installer

`scripts/build-linux-assets.sh <out-dir>` cross-builds `river-pilot-daemon` and
`river-pilot-installer` for linux-aarch64 and linux-x86_64 against glibc 2.31, and
packages the release assets: `river-pilot-daemon-linux-aarch64.tar.gz`,
`river-pilot-daemon-linux-x86_64.tar.gz` (each holding the daemon, its `build-id`
and `THIRD-PARTY-NOTICES.txt`), `river-pilot-installer-linux-aarch64`, and
`river-pilot-installer-linux-x86_64`. It writes the notices beside them first
(below), for `build-macos-app.sh` and `linux-bundle.sh` to bundle.

A Cargo configuration that sets `HOST_CC` (for example a compiler cache in
the `[env]` of `~/.cargo/config.toml`, which Cargo also reads for any
checkout under your home directory) breaks this cross-build on an aarch64
Linux host: `aws-lc-sys` then compiles with the host's compiler and glibc headers
instead of Zig's, and the link fails on `__isoc23_*` symbols. Build from a
checkout outside that directory with a clean `CARGO_HOME`, or without that
setting.

## Third-party notices

Every release build carries `THIRD-PARTY-NOTICES.txt`: River Pilot's `NOTICE`, the
license texts and NOTICE files of the third-party software it ships, and
River Pilot's `LICENSE`. The desktop app shows it on the About page of Settings,
the phone apps under Settings → Third-party licenses.

```sh
(cd apps/desktop && pnpm install --frozen-lockfile)
python3 scripts/third-party-notices.py <out-file>               # the desktop app
python3 scripts/third-party-notices.py --app ios <out-file>     # the iPhone app
(cd apps/android && ./gradlew :app:thirdPartyNotices)            # the Android app
```

- Rust: the crates the desktop app links, which include those of
  `river-pilot-daemon` and `river-pilot-installer`, for the release targets in
  `about.toml`, without dev-dependencies. [cargo about](https://github.com/EmbarkStudios/cargo-about)
  renders them with `scripts/third-party-notices.hbs`; the script downloads
  its pinned release into the Cargo target directory (or
  `$RIVER_PILOT_CARGO_ABOUT_CACHE`, which CI caches under
  `--cargo-about-key`) when it is not there, and checks it against its
  SHA-256 before every run. cargo about runs `--offline` after `cargo
  fetch`. When cargo about cannot read a crate's license file it falls back
  to the license's standard text, which drops the crate's copyright notice,
  and the script fails: clarify the crate in `about.toml` with its own file
  or its repository's, pinned by SHA-256.
- JavaScript: the desktop frontend's production packages
  (`pnpm licenses list --prod`), with each package's license and NOTICE
  files. A package published without a license file gets its repository's,
  at the commit it was published from, pinned by SHA-256 in the script.
- iPhone app: the crates its sync library (`crates/mobile-ffi`) links for
  iOS devices, rendered the same way, with the uniffi_bindgen templates its
  generated Swift binding is written from (MPL-2.0); and the Swift packages
  `apps/ios/RiverPilotKit/Package.resolved` pins, each with its repository's
  license and NOTICE files at the pinned revision, and those of what it
  compiles in, pinned by SHA-256 in the script: swift-markdown's, and
  swift-cmark's whole `COPYING`, with the MIT notices of the code it derives
  from, and the Unicode notice and license of the data its case folding is
  generated from. A new pin or revision fails until its files are read
  again, and the archive builds only the pinned revisions.
- **No pinned file is read from the network.** Every upstream file the script
  and `about.toml` pin (repositories' license files, SPDX texts, NOTICE
  files) is kept verbatim in `scripts/notices-upstream`, with the URLs it
  was taken from and its SHA-256 in its `index.json`, and checked on every
  read; `REUSE.toml` names each one's holder and license. A new or changed
  pin fails until `python3 scripts/third-party-notices.py --vendor` keeps
  it (downloading it, checked against its pin) and drops what nothing pins
  any more; commit what it changes.
- Android app: the libraries its release build packages, which the Gradle
  task `thirdPartyNotices` lists with their AARs, jars and POMs. Each gets
  the license its POM, or a parent POM, names, with the license and NOTICE
  files its AAR and jars carry. A library under the Apache License 2.0 alone
  that carries no file gets that license's text; one under a license that
  names a holder must carry its file, or the script pins its repository's.
  What a library carries that its files do not cover is pinned beside it:
  okhttp's Public Suffix List data (MPL-2.0), kotlin-stdlib's code derived
  from ThreeTen Backport (BSD-3-Clause), and the kotlinx libraries'
  repository NOTICE files. A pin holds for the version it was read for, and
  a license the script does not know, or a POM that names several, fails.
- All of them accept only the licenses `deny.toml` allows (`about.toml`
  repeats the list), plus EPL-2.0 for elkjs, whose entry says where its
  source code is. Crates under MPL-2.0 say where theirs is too. A package
  that declares no license is listed by hand in the script after its
  license file is read.

Where it ships: `River Pilot.app/Contents/Resources/`, beside `river-pilot` in the Linux
desktop bundle, and beside `river-pilot-daemon` in its tarball, which
`river-pilot-installer` unpacks under `~/.local/share/river-pilot/daemon/<build>/`. The
release scripts also embed it in every binary they build, through
`RIVER_PILOT_THIRD_PARTY_NOTICES` (`crates/installer/build.rs`), so a binary that
travels alone carries it too: `river-pilot-installer licenses` and
`river-pilot-daemon licenses` print it, and a development build says it has none.
The iPhone app bundles it from `apps/ios/River Pilot/`, where the testflight lane
writes it before it archives (`apps/ios/README.md`), and the Android app's
release build as the asset `THIRD-PARTY-NOTICES.txt` (`apps/android/README.md`). The file is generated
when a release is built rather than committed to the repository. The Linux checks
generate it on every pull request, so a dependency it cannot cover fails
there.

## Mobile apps

- iOS: `apps/ios/scripts/build-sync.sh` builds the Rust sync binding, then
  `apps/ios/scripts/ios-test.sh` runs the tests (`apps/ios/README.md`).
- Android: `apps/android/scripts/android-test.sh` runs the tests, lint and a
  release build (`apps/android/README.md`).
