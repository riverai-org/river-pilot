<p align="center">
  <img src="apps/desktop/src-tauri/icons/liquid-glass.png" width="96" height="96" alt="River Pilot icon" />
</p>

<h1 align="center">River Pilot</h1>

<p align="center">A desktop harness for teams of coding agents that keep working while you're away.</p>

<p align="center">
  <a href="https://github.com/riverai-org/river-pilot/releases/latest/download/River-Pilot.dmg"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/download-macos-dark.svg" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/download-macos-light.svg" /><img alt="Download River Pilot for macOS" src="docs/assets/download-macos-light.svg" width="184" height="50" /></picture></a>&nbsp;
  <a href="https://github.com/riverai-org/river-pilot/releases/latest/download/River-Pilot-linux-desktop-x86_64.tar.gz"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/download-linux-dark.svg" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/download-linux-light.svg" /><img alt="Download River Pilot for Linux (x86_64)" src="docs/assets/download-linux-light.svg" width="184" height="50" /></picture></a>&nbsp;
  <a href="https://github.com/riverai-org/river-pilot/releases/latest/download/River-Pilot-windows-x86_64-setup.exe"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/download-windows-dark.svg" /><source media="(prefers-color-scheme: light)" srcset="docs/assets/download-windows-light.svg" /><img alt="Download River Pilot for Windows" src="docs/assets/download-windows-light.svg" width="184" height="50" /></picture></a>
</p>

<p align="center">
  <a href="https://github.com/riverai-org/river-pilot/releases/latest/download/River-Pilot-linux-desktop-aarch64.tar.gz">Linux ARM64 (.tar.gz)</a> ·
  <a href="docs/install.md#the-linux-desktop">Linux install.sh</a> ·
  <a href="https://github.com/riverai-org/river-pilot/releases/latest">Windows MSI / ZIP &amp; All releases</a>
</p>

<p align="center">
  <a href="docs/install.md">Install</a> ·
  <a href="docs/use-river-pilot-from-your-phone.md">Phones</a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="https://github.com/riverai-org/river-pilot/discussions">Discussions</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/warp-team-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/warp-team-light.png" />
    <img alt="River Pilot multi-agent warp with Captain chat and shared live plan" src="docs/assets/warp-team-light.png" width="100%" />
  </picture>
</p>

River Pilot is not a code editor. It runs teams of coding agents across many
projects, on your own machines. Each piece of work is a **thread**: an agent
with its own conversation, folder or git worktree, scratchpad, plans and pull
requests. Threads run inside `river-pilot-daemon`, not in the window, so they
keep going when you close the app, and a restart or an update resumes the
turns it interrupted. Threads on a remote server keep working while your
laptop sleeps.

Group threads into **warps**, let them delegate to each other, and make a
thread **persistent** so it keeps watch between your messages. Link a Linux
server or cloud VM as a **host** and run threads there as easily as on your
laptop. Follow and steer all of it from the app.

Agents can spawn new threads, manage warps, send messages, answer questions
and operate the whole River Pilot harness via tool calls. Build agent teams and delegate
responsibilities across multiple model families to complete large complex tasks.
For huge projects, ask your agent to "plan a warp", then watch your team collaborate!

## What you get

- **Your models, your keys.** OpenAI, Anthropic, Google, OpenRouter, Groq,
  DeepSeek, xAI and more, any OpenAI-compatible server, or a local model in
  Ollama or LM Studio. River Pilot calls each provider's API directly, with no
  account and no server of its own in between.
- **Tuned for most major model providers.** River Pilot supports most providers' native
  endpoints, including `/v1/chat/completions`, `/v1/responses`, `/v1/messages`
  and Gemini's Interactions API.
  It also uses a custom compaction engine that works consistently across models,
  and has been tuned for running over many compactions.
- **Threads that outlive the window.** The daemon owns every agent loop,
  independent of the window.
- **Many agents at once.** Warps group the threads of one workstream. Threads
  spawn workers, delegate plans, ask a reviewer for a verdict, and watch each
  other settle. A Chief of Staff thread can run your projects and bring you
  only what needs you.
- **Git built in.** A worktree per thread, pull requests followed from CI to
  the merge queue, and, if you turn it on, merged worktrees cleaned up.
- **One list of what needs you.** Questions, approvals and PRs to merge from
  every thread and host, on the desktop and on your phone.

  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/needs-you-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/needs-you-light.png" />
    <img alt="River Pilot Chief of Staff decision dock and Needs you status board" src="docs/assets/needs-you-light.png" width="100%" />
  </picture>

- **Your machines.** Link hosts over SSH. Every thread on every host shows in
  one window, and a thread runs where its code and credentials are.
- **Your phone.** The iPhone and Android apps connect straight to your
  computer over Tailscale, a VPN or your Wi-Fi, with no relay.
- **Private by default.** Your threads stay on your machines. River Pilot talks to
  the model providers you choose and to GitHub for updates, and sends no
  telemetry.
- **Open source.** Apache-2.0, built in Rust and React.

## Install

### Desktop app

- **macOS** (Apple silicon, macOS 14 or newer): download **`River-Pilot.dmg`** from
  the [latest release](https://github.com/riverai-org/river-pilot/releases/latest),
  open it, and drag River Pilot to Applications.
- **Windows** (x86_64, Windows 10/11; also runs on Windows 11 ARM64 via Prism):
  download **`River-Pilot-windows-x86_64-setup.exe`** (per-user NSIS installer),
  **`River-Pilot-windows-x86_64.msi`**, or **`River-Pilot-windows-x86_64.zip`**
  (portable bundle including `river-pilot.exe` and `river-pilot-daemon.exe`) from the
  [latest release](https://github.com/riverai-org/river-pilot/releases/latest), or
  install from PowerShell (requires `minisign` via `winget install jedisct1.minisign`
  or the [GitHub CLI](https://cli.github.com) signed in with `gh auth login` for
  cryptographic signature verification):

  ```powershell
  irm https://raw.githubusercontent.com/riverai-org/river-pilot/main/install.ps1 | iex
  ```

  Windows releases are verified with `SHA256SUMS`, minisign updater signatures, and
  GitHub SLSA build provenance attestations. If an installer is not Authenticode-signed,
  Windows SmartScreen may display an "Unknown publisher" prompt on first launch; verify
  the download against `SHA256SUMS` or `gh attestation verify` before proceeding.
- **Linux** (x86_64 or aarch64, glibc 2.35 and WebKitGTK 4.1, such as
  Ubuntu 22.04 or newer): in a desktop session, run `install.sh`:

  ```sh
  sudo apt-get install -y curl jq minisign libwebkit2gtk-4.1-0 libayatana-appindicator3-1
  curl -fsSL https://raw.githubusercontent.com/riverai-org/river-pilot/main/install.sh | sh
  ```

  On a Mac, the same command installs the app from a terminal (after
  `brew install minisign`).

Installed builds update themselves directly over HTTPS from GitHub releases (no
GitHub CLI required); see [Updates](docs/updates.md).

### Linux daemon

On a Linux x86_64 or aarch64 server or cloud VM without a desktop session,
the same `install.sh` command installs `river-pilot-daemon` as a systemd user
service. From your computer, add any Linux x86_64 or aarch64 machine you
reach over SSH in **Settings → Connections → Hosts**: River Pilot checks it and
offers to install or update its daemon there. `river-pilot daemon install <host>`
does the same from a terminal. See [Hosts](docs/hosts.md).

### Phone

Android: the APK from the
[`river-pilot-android/latest`](https://github.com/riverai-org/river-pilot/releases/tag/river-pilot-android/latest)
release. iPhone: releases go out through TestFlight, or build it yourself with
Xcode ([apps/ios](apps/ios/README.md)). Then pair the phone with your computer:
[Use River Pilot from your phone](docs/use-river-pilot-from-your-phone.md).

### From source

The desktop app, the daemon and the phone apps all build from this
repository; [Building River Pilot](docs/building.md) lists each platform's
prerequisites.

## First run

River Pilot asks for a working folder, then for model access, then offers to start
a first thread that writes `hello-river-pilot.txt`, so you can see an agent work.

For model access, choose **Use your own providers** and add one in
**Settings → Providers**:

- an API key for OpenAI, Anthropic, Google, OpenRouter or another listed
  provider;
- **Custom**: any OpenAI-compatible server, by its base URL and key;
- a local server: Ollama or LM Studio.

`OPENAI_API_KEY`, `ANTHROPIC_API_KEY` or `GEMINI_API_KEY` in the environment
that launches River Pilot also works. Builds that include ChatGPT sign-in can use
a ChatGPT plan instead, and the first-run screen may offer a hosted sign-in.
All of these are optional: River Pilot works fully with your own keys.
[Connect a model](docs/providers.md) covers every option.

## Documentation

- [Install River Pilot](docs/install.md) and [Onboarding](docs/onboarding.md)
- [Connect a model](docs/providers.md)
- [Using River Pilot](docs/using-river-pilot.md): threads, messages, questions, search,
  split view
- [Agents working together](docs/agents.md): warps, persistent threads,
  reviewers, pull requests
- [Notifications, Needs you and the Status board](docs/status-board.md)
- [Chief of Staff](docs/chief-of-staff.md)
- [Hosts](docs/hosts.md) and [The daemon and the CLI](docs/daemon-and-cli.md)
- [Use River Pilot from your phone](docs/use-river-pilot-from-your-phone.md)
- [Privacy](docs/privacy.md)

[All docs](docs/README.md) has the full list.

## Troubleshooting

River Pilot is open source. If you run into issues, ask your agent to help fix it!
`cmd+shift+d` (Ctrl+Shift+D on Windows and Linux) opens a debug thread on this
machine.

## Contributing

River Pilot is open source under Apache-2.0 — read it, build it
([Building River Pilot](docs/building.md)), and fork it freely. Report bugs and
feature requests in
[GitHub Issues](https://github.com/riverai-org/river-pilot/issues), ask questions in
[GitHub Discussions](https://github.com/riverai-org/river-pilot/discussions), and
report security issues privately as [SECURITY.md](SECURITY.md) describes.
Because the codebase moves fast, we do not accept unsolicited pull requests;
see [CONTRIBUTING.md](CONTRIBUTING.md) for our pull-request policy.

## License

River Pilot is licensed under the [Apache License, Version 2.0](LICENSE). See
[NOTICE](NOTICE) for copyright and third-party attributions.
