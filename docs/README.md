# River Pilot docs

## Getting started

- [Install River Pilot](install.md): the desktop app on macOS and Linux, the Linux
  daemon, phones, and your first run
- [Connect a model](providers.md): API keys, OpenAI-compatible servers, local
  models, sign-ins, and how River Pilot talks to providers
- [Onboarding](onboarding.md): the first-run checklist, from the desktop or a
  shell, and an offline rehearsal

## Using River Pilot

- [Using River Pilot](using-river-pilot.md): threads, messages, attachments, questions,
  search, split view, forking, instructions and the scratchpad
- [Agents working together](agents.md): warps, persistent threads, delegation,
  reviewers, watching threads, pull requests
- [Notifications, Needs you and the Status board](status-board.md)
- [Chief of Staff](chief-of-staff.md): one thread that runs your projects
  through worker threads
- [Memory](memory.md): what you ask River Pilot to remember, across threads
- [Folders and worktrees](workspaces.md)
- [iOS Simulator and Android Emulator](ios-simulator.md): watch and drive an
  iOS simulator (Xcode) or an Android emulator (Android SDK), and the
  `simulator` tool for agents
- [Web search](web-search.md)
- [Interactive HTML previews](interactive-pages.md): sandboxed HTML preview
  isolation and opt-in page-to-thread replies

## Your machines

- [Hosts](hosts.md): link servers and other machines, and run threads on them
- [The daemon and the CLI](daemon-and-cli.md): `river-pilot-daemon`, the `river-pilot`
  command line, events from scripts, and `river-pilot://` links
- [Use River Pilot from your phone](use-river-pilot-from-your-phone.md), and
  [how phones connect](phones.md)
- [Updates](updates.md): update channels, and how the installer updates and
  rolls back

## Settings

- [Settings](settings.md): where settings live, and searching them
- [Appearance](appearance.md): themes, your own theme, text sizes
- [Keyboard shortcuts](keyboard-shortcuts.md)
- [Privacy](privacy.md): what leaves your machine, and deleting local history
- [Telemetry](telemetry.md): off unless a build includes it and you opt in;
  every field it can send

---

## Working on River Pilot

Start with [Building River Pilot](building.md) and the engineering rules in
[AGENTS.md](../AGENTS.md); see [CONTRIBUTING.md](../CONTRIBUTING.md) for our
pull-request policy.

- [Building River Pilot](building.md): prerequisites, checks and tests, source
  builds, and developing against a host
- [Releasing River Pilot](releasing.md): signing, build-time settings, and how
  builds are published
- [Architecture](internals/architecture.md)
- [Measuring performance](internals/performance.md)
- [UI lab](internals/ui-lab.md): the window on a fake host, for seeing any
  state without producing it
- [Memory design sources](memory-sources.md)
