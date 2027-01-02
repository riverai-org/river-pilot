# Install River Pilot

River Pilot is a desktop app for macOS, Windows, and Linux, a daemon that runs your agent
threads (`river-pilot-daemon`), and phone apps that connect to it. This page covers
installing each of them and your first run. To build River Pilot yourself, see
[Building River Pilot](building.md).

## macOS

River Pilot runs on an Apple silicon Mac with macOS 14 or newer.

Download **[`River-Pilot.dmg`](https://river.ai/downloads/river-pilot/latest/River-Pilot.dmg)**, open
it, and drag River Pilot to Applications. [`River-Pilot-macOS.zip`](https://river.ai/downloads/river-pilot/latest/River-Pilot-macOS.zip) holds
the same signed and notarized app. Every build is on the
[Releases page](https://github.com/riverai-org/river-pilot/releases).

If an older River Pilot is already in Applications, drag this one to your Desktop
instead, rename it there (for example, River Pilot Next), then move it into
Applications. Drag it in Finder: moving it with `mv` in Terminal can make
macOS run it from a temporary read-only location (App Translocation), from
which it cannot update itself.

A renamed River Pilot is a separate copy: it has its own settings, threads and
daemon, and [updates itself](updates.md#renamed-copies-on-a-mac). If you rename
the only River Pilot you have, it opens empty, and within the hour River Pilot
installs itself again under its old name. To see your existing threads, open
that one, or give the app its old name back.

### From a terminal

`install.sh` installs the same release from a terminal over direct HTTPS (no
GitHub CLI required). Install `minisign` (`brew install minisign`), quit
River Pilot, and run:

```sh
curl -fsSL https://raw.githubusercontent.com/riverai-org/river-pilot/main/install.sh | sh
```

The installer verifies `River-Pilot.app.tar.gz` before extracting it — against the
embedded updater key with `minisign` (`brew install minisign`), or with
`gh attestation verify` if `gh` is installed without `minisign` — inspects the archive entries, then
verifies the signed, notarized app, replaces `/Applications/River Pilot.app`, and
writes the `river-pilot` launcher to `~/.local/bin`; add that to `PATH`. It also
writes the LaunchAgent that keeps `river-pilot daemon run` alive.
`RIVER_PILOT_CHANNEL=main` installs the main channel's latest build instead of the
latest release ([Updates](updates.md)).

## Windows

River Pilot runs on 64-bit Windows 10 and Windows 11 (x86_64 natively, and
Windows 11 ARM64 through Prism emulation).

Download one of the Windows x86_64 artifacts (also listed on the
[latest release](https://github.com/riverai-org/river-pilot/releases/latest)):

- **[`River-Pilot-windows-x86_64-setup.exe`](https://river.ai/downloads/river-pilot/latest/River-Pilot-windows-x86_64-setup.exe)** — per-user NSIS installer
  (installs to `%LOCALAPPDATA%\River Pilot` with Start Menu and uninstaller
  entries, no administrator elevation required).
- **[`River-Pilot-windows-x86_64.msi`](https://river.ai/downloads/river-pilot/latest/River-Pilot-windows-x86_64.msi)** — WiX MSI installer for enterprise
  deployment.
- **[`River-Pilot-windows-x86_64.zip`](https://river.ai/downloads/river-pilot/latest/River-Pilot-windows-x86_64.zip)** — portable bundle containing
  `river-pilot.exe`, `river-pilot-daemon.exe`, `river-pilot-installer.exe`, and
  `THIRD-PARTY-NOTICES.txt`.

Each Windows bundle includes the local daemon (`river-pilot-daemon.exe`) and
CLI. Local IPC uses per-user Windows Named Pipes restricted to your Windows user
SID. API keys you save are encrypted with Windows DPAPI; sign-in sessions and
this computer's connection key are files only your Windows user can open, and are
not encrypted. Agent commands run inside Win32 Job Objects via PowerShell
(`pwsh.exe` if installed, else Windows `powershell.exe`).

> **Note on Windows SmartScreen:** Every Windows artifact is published with
> `SHA256SUMS`, a minisign signature (`*.sig`), and a GitHub SLSA provenance
> attestation. Until Azure Artifact Signing credentials are enabled for a
> release environment, Windows installers are Authenticode-unsigned and
> SmartScreen may show an "Unknown publisher" dialog on first run — verify the
> file's SHA-256 hash or GitHub attestation before clicking **Run anyway**.

### From PowerShell

`install.ps1` downloads the latest release, checks it against `SHA256SUMS` and
its signature against the pinned updater public key, installs River Pilot, and
adds `%LOCALAPPDATA%\River Pilot` to your user `PATH`. It needs nothing
installed first: without `minisign`, it checks the signature with a pinned copy
of the official one, which it deletes afterwards.

```powershell
irm https://raw.githubusercontent.com/riverai-org/river-pilot/main/install.ps1 | iex
```

Set `$env:RIVER_PILOT_CHANNEL = 'main'` before running the one-liner (or
download `install.ps1` and pass `-Channel main` / `-Mode portable`) to install
the `main` channel or unpack the portable zip instead of running the NSIS
installer.

## The Linux desktop

The desktop app runs on Linux on `x86_64` or `aarch64` with **glibc 2.35 and
WebKitGTK 4.1** or newer: Ubuntu 22.04/24.04+, Debian 12/13+, Fedora 38+,
openSUSE Leap 15.6+ / Tumbleweed, and RHEL/Rocky/AlmaLinux 10 (with EPEL 10).
RHEL/Rocky/AlmaLinux 9 is not supported for the desktop app because EL9 does
not ship WebKitGTK 4.1 (`libwebkit2gtk-4.1.so.0`) in standard repositories
(the headless Linux daemon runs on glibc 2.31+, including EL9).

### Native `.deb` and `.rpm` packages

Download the package for your architecture (`x86_64` or `aarch64`) — also listed on the
[latest release](https://github.com/riverai-org/river-pilot/releases/latest):

- **Debian / Ubuntu** ([`River-Pilot-linux-x86_64.deb`](https://river.ai/downloads/river-pilot/latest/River-Pilot-linux-x86_64.deb), [`River-Pilot-linux-aarch64.deb`](https://river.ai/downloads/river-pilot/latest/River-Pilot-linux-aarch64.deb)):

  ```sh
  sudo apt install ./River-Pilot-linux-x86_64.deb
  ```

- **Fedora / RHEL 10 / Rocky 10 / AlmaLinux 10** ([`River-Pilot-linux-x86_64.rpm`](https://river.ai/downloads/river-pilot/latest/River-Pilot-linux-x86_64.rpm), [`River-Pilot-linux-aarch64.rpm`](https://river.ai/downloads/river-pilot/latest/River-Pilot-linux-aarch64.rpm)):

  On **AlmaLinux 10** or **Rocky Linux 10**, enable CRB and EPEL 10 first so `webkit2gtk4.1` is available:

  ```sh
  sudo dnf install -y epel-release
  sudo dnf config-manager --set-enabled crb
  ```

  On **RHEL 10**, enable CodeReady Builder and EPEL 10 first:

  ```sh
  sudo subscription-manager repos --enable "codeready-builder-for-rhel-10-$(arch)-rpms"
  sudo dnf install -y https://dl.fedoraproject.org/pub/epel/epel-release-latest-10.noarch.rpm
  ```

  Then install River Pilot (on Fedora, run this directly):

  ```sh
  sudo dnf install ./River-Pilot-linux-x86_64.rpm
  ```

- **openSUSE**:

  ```sh
  sudo zypper install ./River-Pilot-linux-x86_64.rpm
  ```

Each package installs River Pilot into `/usr/lib/river-pilot/` (alongside
`THIRD-PARTY-NOTICES.txt` and the remote `daemon/linux-{x86_64,aarch64}` binaries
that `river-pilot daemon install <host>` uploads), places the `river-pilot`
launcher in `/usr/bin/river-pilot`, and registers the desktop entry
(`/usr/share/applications/ai.river.pilot.desktop`) and hicolor icons. Package
installs disable in-app self-updates so your system package manager owns
upgrades; install a newer `.deb` or `.rpm` to upgrade.

If you previously installed River Pilot with `install.sh`, remove the user-local
launcher and desktop entry so `/usr/bin/river-pilot` and the system menu entry
take precedence:

```sh
systemctl --user disable --now river-pilot-desktop-heal.timer 2>/dev/null || true
rm -f ~/.local/bin/river-pilot ~/.local/share/applications/ai.river.pilot.desktop
rm -rf ~/.local/lib/river-pilot
```

### Rootless per-user install (`install.sh`)

To install without root and receive automatic in-app updates, run `install.sh`
from a graphical session. It needs `curl`, `jq`, `minisign`, and a systemd user
session (no GitHub CLI required); the window needs WebKitGTK:

```sh
sudo apt-get install -y curl jq minisign libwebkit2gtk-4.1-0 libayatana-appindicator3-1
curl -fsSL https://raw.githubusercontent.com/riverai-org/river-pilot/main/install.sh | sh
```

What the installer does:

`install.sh` reads the channel from GitHub, downloads the
`linux-desktop-<arch>` bundle its manifest names, checks its minisign
signature against the updater key, and hands it to the `river-pilot-installer`
inside it. Nothing needs root. The installer puts the app in
`~/.local/lib/river-pilot/River Pilot` (the `river-pilot` window binary, `river-pilot-installer`, the
daemon builds `river-pilot daemon install` uploads, `THIRD-PARTY-NOTICES.txt`, and
`bundle.json`, which records the build as `Info.plist` does on a Mac), and
writes:

- `~/.local/lib/river-pilot/river-pilot-window`, which starts the window;
- `~/.local/bin/river-pilot`, the launcher, unless one there runs another build (a
  source build's from `just install-cli`), which it leaves alone;
- an app menu entry, `~/.local/share/applications/ai.river.pilot.desktop`,
  and its icon;
- `river-pilot-desktop-heal.service` and `.timer` under `~/.config/systemd/user`,
  which run `~/.local/lib/river-pilot/river-pilot-installer heal` five minutes after login
  and hourly after that.

Updates work as on a Mac: the window offers a staged build and
`river-pilot-installer apply` restarts into it, or the hourly heal installs it while
River Pilot is closed; a build that does not load is swapped back out. The
installer keeps the desktop's state in `~/.local/state/river-pilot/desktop-installer`,
apart from a `--daemon` install's, so one machine can run both. The window
starts its own daemon from the installed binary and replaces one that runs
another build the next time it opens; there is no daemon unit for it. On a
machine that also runs river-pilot-daemon as a systemd service (`river-pilot-installer
install --daemon`), which owns the machine's daemon socket and store,
`river-pilot-window` attaches the window to that daemon instead, and the launcher
sends `river-pilot daemon run|start|stop|status|attach|link|send|cli` to it. With
no `DISPLAY` or `WAYLAND_DISPLAY`, `install.sh` installs the daemon instead;
`RIVER_PILOT_TARGET=desktop` or `daemon` picks one.

## The Linux daemon

On a Linux x86_64 or aarch64 machine without a desktop session, such as a
server or a cloud VM, the same `install.sh` command installs `river-pilot-daemon`
as a systemd user service, which systemd restarts and the installer keeps
updated. It needs `curl`, `minisign`, and systemd (no GitHub CLI required). See
[Daemon as a systemd service](daemon-and-cli.md#daemon-as-a-systemd-service).

From your computer, add any Linux x86_64 or aarch64 machine (glibc 2.31 or
newer) you reach over SSH in **Settings → Hosts** to see and
start threads there. River Pilot checks the host and offers to install or update
its daemon. `river-pilot daemon install <host>` does the same from a terminal. See [Hosts](hosts.md) and
[The daemon and the CLI](daemon-and-cli.md).

A new server has no model to use yet. Once its daemon runs, ask what is left
to set up:

```sh
~/.local/share/river-pilot/daemon/current/river-pilot-daemon onboard doctor
```

It prints the exact command to run next, with the daemon's path, so you can
copy it as it is. To use a hosted account, that is a `sign-in code` command:
it prints a page to open on any device, such as your phone, and reads the code
that page shows
([Signing in with a code](providers.md#signing-in-with-a-code)).

## Verifying downloads

Every desktop/daemon release publishes `SHA256SUMS` (signed with the updater
key as `SHA256SUMS.sig`) and GitHub SLSA build provenance attestations for
its release assets; Android releases publish `SHA256SUMS` and an attestation
for `river-pilot-android.apk`. Verify any downloaded file with:

```sh
shasum -a 256 -c --ignore-missing SHA256SUMS
gh attestation verify <downloaded-file> --repo riverai-org/river-pilot
```

## Phones

The River Pilot app for iPhone and Android connects to River Pilot on your
computer, end to end encrypted, directly or through a relay that can't read it.
You don't need a River Pilot account.
[Use River Pilot from your phone](use-river-pilot-from-your-phone.md) covers installing it
and pairing it.

## Build from source

[Building River Pilot](building.md) covers the prerequisites, the checks and tests,
and [running a source build](building.md#install-from-source) beside an
installed River Pilot.

## First run

On first launch River Pilot asks for a working folder, then for model access, then
starts a first thread that creates `hello-river-pilot.txt` with the line
`River Pilot onboarding works.`

For model access, click a provider under **Your own providers**, or **More
providers** for the full list: an API key for OpenAI, Anthropic, Google,
OpenRouter or another listed provider, any OpenAI-compatible server by URL and
key, or a local model in Ollama or LM Studio. Add as many as you like, then
click **Continue**. The first-run screen may also offer to
sign in to a hosted account; that is optional, and the sign-ins a build
includes are listed in [Connect a model](providers.md). Where that account
comes with a launch offer, setup asks its service whether the offer is on
before showing it ([Privacy](privacy.md#launch-offers-at-setup)). River Pilot calls each
provider's own API: a typed key is checked before it is saved and kept out of
`config.toml` (on macOS it goes to Keychain). Environment variables such as
`OPENROUTER_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` or `GEMINI_API_KEY`
also work for development and automation. A build you make yourself sends no usage analytics; the published desktop app asks at first launch, with the box already ticked, and sends them until you turn them off ([Privacy](privacy.md#usage-analytics-in-the-desktop-app)).

On a host without a window, `river-pilot-daemon onboard` sets and checks the same
state from a shell (`~/.local/share/river-pilot/daemon/current/river-pilot-daemon` on a
host where `install.sh` installed it). `onboard doctor` prints the command that
signs in to a hosted account. To add a key of your own instead, pass it on
stdin so it stays out of your shell history:

```sh
printf '%s' "$OPENAI_API_KEY" | river-pilot-daemon onboard provider openai --key-stdin
river-pilot-daemon onboard workspace ~/code
river-pilot-daemon onboard doctor
```

`onboard doctor` also says whether the GitHub CLI can read a repository.

To rehearse first run without touching your own River Pilot, set `RIVER_PILOT_HOME` to a
scratch directory, or run the offline demo from a checkout:

```sh
scripts/onboarding-demo.sh --wipe
```

It creates a scratch profile, starts an offline model fixture, creates the
first thread, and prints what to look for. [Onboarding](onboarding.md) covers
the full quickstart, the demo, and how to wipe it.
