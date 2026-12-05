# Releasing River Pilot

River Pilot publishes the macOS app, the Linux daemon, the Linux desktop, and
the Windows desktop as GitHub releases of this repository; `install.sh`,
`install.ps1`, the app's updater and `river-pilot-installer` download them
directly over HTTPS (falling back to `GH_TOKEN`, `GITHUB_TOKEN`, or `gh` only
when GitHub won't serve the release without authentication). The **River Pilot**
workflow builds, signs, notarizes and publishes them ([How builds are
published](#how-builds-are-published)). Android APKs and TestFlight builds have
their own workflows.

Nothing in this repository holds a signing key. Until the values below are
set, every workflow builds unsigned and says in a notice which secrets are
missing, and `install.sh` and the updater refuse to install anything.

## Before the first release

### Values committed to the repository

These are public values. This repository commits its release team's and updater key's; a fork replaces them with its own (`install.sh` and the updater refuse to install anything while either is a placeholder):

| Value | Where | What |
| --- | --- | --- |
| `team_sha256=` | `install.sh` | The SHA-256 of the ID of the Apple Developer team that signs River Pilot.app, from `printf %s <team ID> \| shasum -a 256`. `install.sh` reads the downloaded app's signing team, checks it against this hash, then verifies the signature, notarization and bundle identifier against that team. `scripts/release.sh` refuses to sign while it does not match `APPLE_TEAM_ID`. |
| `updater_key=` / `$updater_key =` | `install.sh`, `install.ps1` | The updater's minisign public key (the second line of the key file). |
| updater key | `crates/installer/src/updater.pub` | The same public key, base64 of the whole minisign `.pub` file. `river-pilot-installer` refuses every update while it is `UPDATER_PUBLIC_KEY_PLACEHOLDER`. `scripts/release.sh` refuses to sign while `install.sh` or `install.ps1` embeds another key. |

The team is committed as a hash so that the repository names no signing
identity; the hash pins it as firmly as the ID, since a signer cannot choose
its Apple team ID.

No build sends or receives push notifications.

Generate the updater key pair once, and keep the private key and its
password only in the secrets below and an offline copy (a password manager):

```sh
cd apps/desktop
pnpm exec tauri signer generate -w ~/river-pilot-updater.key   # asks for a password
base64 -d < ~/river-pilot-updater.key.pub | sed -n 2p           # install.sh's updater_key
cp ~/river-pilot-updater.key.pub ../../crates/installer/src/updater.pub
```

A new updater key means a desktop built with the old one never updates to a
build signed with the new one: its users reinstall once with `install.sh`.

### Repository secrets and variables

The signing jobs run in two GitHub environments with the same protection:
the **River Pilot** workflow's macOS release job, when it signs, in `release`, and the phone
apps' jobs (the Android release, TestFlight, the iOS profile job, the
TestFlight distribute job and the mobile secrets check) in `mobile-release`.
So a phone app's failed run never marks the desktop's `release` deployment
failed. Any writer can read repository secrets from a pull request branch's
workflow run, so keep the secrets in those environments instead, each secret
in the environment the table below names, and let only `main` and `release-*`
tags deploy to them:

```sh
for env in release mobile-release; do
  gh api -X PUT repos/<owner>/<repo>/environments/$env \
    --input - <<<'{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
  gh api -X POST repos/<owner>/<repo>/environments/$env/deployment-branch-policies -f name=main -f type=branch
  gh api -X POST repos/<owner>/<repo>/environments/$env/deployment-branch-policies -f name='release-*' -f type=tag
done
gh secret set <NAME> --env <environment> --repo <owner>/<repo>   # each secret below
```

The tag policy matches a tag's name, not where it points, so only admins may
create, move or delete `release-*` tags. Otherwise any writer could push such
a tag on an unreviewed commit whose workflow reads the secrets. This
repository's ruleset **Protect release tags** does that; nothing in the
release flow creates a `release-*` tag (the workflows create only `river-pilot/…`
and `river-pilot-android/…` release tags), so it needs no bypass but the admin
role. To set it up in a fork:

```sh
gh api -X POST repos/<owner>/<repo>/rulesets --input - <<'EOF'
{"name": "Release tags", "target": "tag", "enforcement": "active",
 "conditions": {"ref_name": {"include": ["refs/tags/release-*"], "exclude": []}},
 "rules": [{"type": "creation"}, {"type": "update"}, {"type": "deletion"}],
 "bypass_actors": [{"actor_id": 5, "actor_type": "RepositoryRole", "bypass_mode": "always"}]}
EOF
```

(Role 5 is the repository's admin role.) Required reviewers on the
environments are the other way to close it.

A signing dispatch (**Validate only**, **Publish**, an Android release, a
TestFlight upload) therefore runs only `main`'s reviewed code: dispatched
from any other branch, its signing job stops before it starts.

Repository secrets of the same names still work, but any writer can read
them, so delete them once the environment holds them. Variables are public
and can stay repository variables. Dispatch **River Pilot mobile secrets check**
(`river-pilot-mobile-secrets-check.yml`) from `main` to check the match and
Android signing secrets without building or publishing anything. It doesn't
check the App Store Connect key: the TestFlight upload and distribute
workflows use that key as they distribute a build, and the distribute
workflow builds nothing.

| Name | Kind | Used by | What |
| --- | --- | --- | --- |
| `APPLE_TEAM_ID` | variable | river-pilot.yml, iOS workflows | The Apple Developer team ID. The macOS build also bakes it into `river-pilot-installer` (`RIVER_PILOT_APPLE_TEAM_ID`), which verifies installed bundles against it. |
| `APPLE_SIGNING_IDENTITY` | variable | river-pilot.yml | The Developer ID Application identity's full name, such as `Developer ID Application: <Organization> (<team ID>)`. |
| `APPLE_CERTIFICATE_P12_BASE64` | secret in `release` | river-pilot.yml | The Developer ID Application certificate and key, as a base64 `.p12`. |
| `APPLE_CERTIFICATE_PASSWORD` | secret in `release` | river-pilot.yml | The `.p12`'s password. |
| `APPLE_NOTARY_ID` | secret in `release` | river-pilot.yml | The Apple ID that notarizes. |
| `APPLE_NOTARY_PASSWORD` | secret in `release` | river-pilot.yml | That Apple ID's app-specific password. |
| `TAURI_SIGNING_PRIVATE_KEY` | secret in `release` | river-pilot.yml | The updater's minisign private key. |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | secret in `release` | river-pilot.yml | Its password, if it has one. |
| `IOS_APP_STORE_CONNECT_KEY_ID`, `IOS_APP_STORE_CONNECT_ISSUER_ID`, `IOS_APP_STORE_CONNECT_API_KEY` | secrets in `mobile-release` | iOS workflows | An App Store Connect API key. |
| `FASTLANE_MATCH_PASSWORD` | secret in `mobile-release` | iOS workflows | The passphrase of the match repository. |
| `IOS_MATCH_GIT_URL` | secret in `mobile-release` | iOS workflows | The private repository fastlane match keeps the iOS certificate and profile in. |
| `IOS_MATCH_APP_CLIENT_ID` | variable | iOS workflows | The client ID of the GitHub App installed on the match repository (below). |
| `IOS_MATCH_APP_PRIVATE_KEY` | secret in `mobile-release` | iOS workflows | That App's private key, the whole `.pem` file. |
| `IOS_TESTFLIGHT_GROUPS` | secret in `mobile-release` | river-pilot-ios.yml, river-pilot-ios-testflight-distribute.yml | The names of the TestFlight groups each upload joins, separated by commas. When one is external, the build also goes to Beta App Review, unless another build of its version is in review: then only the internal groups get it, and the distribute workflow sends it on once that review ends (`apps/ios/README.md`). Unset, an upload joins no group. Optional. |
| `RIVER_PILOT_ANDROID_KEYSTORE_BASE64` | secret in `mobile-release` | river-pilot-android.yml | The Android release keystore, base64 (`apps/android/README.md`). |
| `RIVER_PILOT_ANDROID_KEYSTORE_PASSWORD`, `RIVER_PILOT_ANDROID_KEY_ALIAS`, `RIVER_PILOT_ANDROID_KEY_PASSWORD` | secrets in `mobile-release` | river-pilot-android.yml | Its password, key alias and key password. |

### The match repository's GitHub App

The iOS workflows reach the match repository through a GitHub App, not a
personal access token: each run mints a token for that repository alone,
read-only for TestFlight and read-write for the profile job. The action
that mints it revokes it after the job, and it expires within the hour in
any case. Create the App once, as an owner of the
account that holds the match repository:

1. Settings → Developer settings → GitHub Apps → **New GitHub App**: any
   name, this repository as the homepage, the webhook off, the repository
   permission **Contents: Read and write** (Metadata read comes with it), no
   events, installable **Only on this account**.
2. On the App's page, **Generate a private key**.
3. **Install App** → **Only select repositories** → the match repository,
   and nothing else.
4. Set the variable and the secret, then delete the downloaded key, keeping
   its only copy in a password manager:

   ```sh
   gh variable set IOS_MATCH_APP_CLIENT_ID --repo <owner>/<repo> --body <client ID>
   gh secret set IOS_MATCH_APP_PRIVATE_KEY --env mobile-release --repo <owner>/<repo> < <app>.private-key.pem
   ```

### Build-time settings

Settings a build of River Pilot takes from where it is built, so no deployment's
values are committed. Each is read, in order, from the build's environment,
the repository root's `.env.local`, then its `.env` (both gitignored, as
`NAME=value` lines); unset, it is empty. `crates/core/build_settings.rs`
lists them and refuses a malformed value, naming the setting but never the
value.

| Name | Default | What |
| --- | --- | --- |
| `RIVER_PILOT_PROVIDER_SIGNIN` | empty: no vendor sign-in | The sign-in to a vendor's own account the build offers beside API keys: `openai` (ChatGPT sign-in, `crates/core/src/chatgpt.rs`, and its preset, tool and desktop commands). A build without it contains no code that offers it, and leaves it out of the default providers and Settings. The release workflow passes the repository variable of this name when set; unset, released builds omit vendor sign-in. CI runs the tests with and without it. |
| `RIVER_PILOT_TELEMETRY_URL` | empty: no telemetry | An OTLP/HTTP collector's base URL, `http://` or `https://`; daemons post to `<url>/v1/traces` and `<url>/v1/metrics`. Only a build with one offers telemetry, and sends only what each user opts into ([Telemetry](telemetry.md)). No workflow passes it, so released builds have none. |
| `RIVER_PILOT_TELEMETRY_AUTH` | empty: no header | The `Authorization` header value sent with it, such as `Bearer <token>`. It is compiled into the binaries, so use a credential that can only submit telemetry. No workflow passes it. |
| `RIVER_PILOT_MIXPANEL_TOKEN` | empty: no usage analytics | The Mixpanel project token the daemon sends usage analytics to, 32 lowercase hex digits, unless a user sets their own in Settings → Privacy. A project token only lets its holder send events. Each user still opts in ([Privacy](privacy.md#usage-analytics)). The release workflow passes the repository variable of this name to the builds it releases, and to nothing else; unset, as in a fork, a release has none. |

Cargo rebuilds when one of these environment variables or an existing `.env`
file changes. After creating a `.env` or `.env.local` that was not there
before, including a `.env.local` beside an existing `.env`, run
`touch crates/core/build_settings.rs` so both build scripts that read it
(river-pilot-core's and the desktop's) run again.

### Apple setup

- Register the App ID `ai.river.pilot` for iOS, and create the App Store Connect app
  (`apps/ios/README.md`, "One-time Apple setup").
- The Android release key is this repository's own: create it as
  `apps/android/README.md` ("The signing key") says. Phones with an APK
  signed by another key uninstall it and install this one once.

## Releasing

- **The main channel** publishes on every push to `main`: the workflow
  builds on macOS, signs, notarizes, publishes the prerelease
  `river-pilot/main-<build_id>` and moves the `river-pilot/main` pointer release. Apps
  and daemons on the main channel (`updateChannel = "main"`) stage it
  within the hour. A push that changed nothing a desktop or daemon build
  reads since the published main build (only the phone apps, `docs/`, or
  the files `scripts/build-required.py` lists) skips the release jobs; so
  does a push already in the published build. A newer push queued behind a
  running publication replaces an older one waiting, and a build older than
  the one `river-pilot/main` names is never promoted over it. Main builds are
  prereleases and never the repository's latest release.
- **The release channel** can be published manually by pushing a `release-*`
  tag on a commit on `main`, or dispatching **River Pilot** with **Publish** and the
  channel. While `AUTO_RELEASE_MAIN` is `"true"` in `.github/workflows/river-pilot.yml`,
  every push to `main` that publishes `main` also builds and publishes a matching
  `release`-channel build (`river-pilot/<build_id>` and `river-pilot/latest`) for the exact
  same commit, reusing the warm macOS and Linux desktop builds rather than
  rerunning tests or cross-building Linux daemons twice. Like `river-pilot/main`,
  automatic `main`-triggered promotion refuses to roll `river-pilot/latest` back to an
  older commit, while manual `release-*` tags and **Publish** dispatches can
  still promote an older commit. Flip `AUTO_RELEASE_MAIN` to `"false"` to return
  to tag- and dispatch-only release publication. Besides the update archive
  (`River-Pilot.app.tar.gz`) and `latest.json`, each build release carries the
  downloads people pick by hand: `River-Pilot.dmg` (the app beside an
  Applications link, signed, notarized and stapled) and `River-Pilot-macOS.zip`
  (the stapled app). A release-channel build becomes the repository's
  latest release once it carries all four advertised direct downloads
  (`River-Pilot.dmg`, `River-Pilot-linux-desktop-x86_64.tar.gz`,
  `River-Pilot-linux-desktop-aarch64.tar.gz`, and
  `River-Pilot-windows-x86_64-setup.exe`), so `releases/latest/download/...`
  never serves a 404 after a partial advisory build; `river-pilot/latest`
  still promotes for every platform the build produced. When rolling back to a
  partial build while GitHub's latest release points to a newer withdrawn
  build, `scripts/release.sh` moves the latest release back to the closest
  complete ancestor release (or fails loudly if none exists) so direct
  downloads never keep serving the withdrawn build.
- The same run builds the Linux desktop for x86_64 and aarch64 on
  GitHub-hosted Ubuntu 22.04 runners (`ubuntu-22.04`, `ubuntu-22.04-arm`); the
  macOS release job bundles them and signs `River-Pilot-linux-desktop-<arch>.tar.gz` with
  `TAURI_SIGNING_PRIVATE_KEY`, the updater key that signs the other assets.
  They need no other secret. A failed Linux build leaves that architecture out
  of the release, and its desktops on the build they have.
- The same run builds the Windows x86_64 desktop and local daemon on
  GitHub-hosted `windows-latest` (`scripts/build-windows-app.ps1`) with
  `contents: read` only (no signing or OIDC credentials in the build job),
  producing `River-Pilot-windows-x86_64-setup.exe` (NSIS),
  `River-Pilot-windows-x86_64.msi` (WiX), `River-Pilot-windows-x86_64.zip`
  (portable), and `River-Pilot-windows-x86_64.tar.gz` (updater archive under
  `"windows-x86_64"` in `latest.json`). All four are signed with
  `TAURI_SIGNING_PRIVATE_KEY`, listed in `SHA256SUMS`, and SLSA-attested by
  `macos-release`. Optional Windows Authenticode signing (`scripts/sign-windows-artifacts.ps1`
  via Azure Artifact Signing) stays inert in CI until Entra OIDC is provisioned
  for a dedicated post-build signing job; until then, Windows artifacts ship
  Authenticode-unsigned without blocking the release.
- **Validate only** signs and notarizes without touching releases.
- A dispatch does only what it was asked, whatever ref it runs on: **Build
  only** and **Validate only** never publish, even on a `release-*` tag.
  Without a **Publish** dispatch, only a pushed `release-*` tag (the release
  channel) or a push to `main` (the main channel) publishes
  (`scripts/release-mode.sh`).
- Android: dispatch **River Pilot Android** on `main` with **release**, or push the
  tag; it publishes `river-pilot-android/<version code>` and moves
  `river-pilot-android/latest`. A dispatch without **release** never publishes.
- iOS: dispatch **River Pilot iOS**, or push the tag; it uploads to TestFlight.

## How builds are published

River Pilot publishes to this repository's GitHub releases.
[Building River Pilot](building.md) says how to build every part by hand, and
[Before the first release](#before-the-first-release) what to set up first.

The **River Pilot** workflow (`.github/workflows/river-pilot.yml`) runs two required checks on
every pull request and merge queue group, on GitHub-hosted Ubuntu runners:
**Linux checks** (Rust
formatting, manifests, Clippy and tests, the tests under cargo-nextest on the
organization's 8-core runner `x64-8c-32gb`; the frontend's type check, lint
and tests; the third-party notices; the release scripts' tests) and **macOS
check** (`scripts/check-macos.sh`), plus an advisory **Windows check** on `windows-latest`. A push to `main` skips both required checks: `main` moves through the merge queue, whose group ran them on
the same commit. It keeps their Cargo caches warm instead (**Cargo cache**
jobs), building and saving one only when it is missing, as when `Cargo.lock`
or the toolchain changed. Hosted macOS minutes are expensive, so the **macOS
build and test** and **macOS release** jobs run only to publish or validate:
for a push to `main` (the main channel), a `release-*` tag (the release
channel) or a dispatch. A push to `main` that changed nothing a desktop or
daemon build reads since the published main build skips them
(`scripts/build-required.py`). **macOS build and test** runs the Rust tests on
macOS and builds `River Pilot.app` and the Linux assets with
`scripts/build-macos-app.sh`; **macOS release** takes that build, as an
artifact, and signs, notarizes and validates or publishes it with
`scripts/release.sh`. A release job whose signing secrets are missing keeps
the unsigned app as a workflow artifact and says which secrets are missing in
a notice. The iOS, iOS end-to-end and Android workflows run for a `release-*`
tag or a dispatch, not for a push to `main`; TestFlight uploads and the signed
APK skip with a notice when their secrets are missing.

A push to `main` that builds, a `release-*` tag, or a **Publish** or
**Validate only** dispatch, also builds the Linux desktop's window and installer natively, one **Linux desktop release
build** job per architecture on Ubuntu 22.04 (the oldest glibc the bundles
support), beside the macOS build. **macOS release** waits for both,
packages each with the daemon builds and the third-party notices from
`River Pilot.app` (`scripts/linux-bundle.sh`), and `release.sh` signs
`River-Pilot-linux-desktop-<arch>.tar.gz` with the updater key that signs the other
assets and publishes it under `linux-desktop-<arch>` in the manifest. The
Linux jobs are advisory: when one fails the release goes out without that
architecture, and its desktops stay on the build they have. **macOS release**
bundles only Linux builds that record the commit and version it publishes.
Pull requests skip them; the release scripts' tests in **Linux checks** package
test bundles with the same script instead.

A dispatch does what its action says, on any ref, a `release-*` tag
included; only a pushed `release-*` tag publishes without one
(`scripts/release-mode.sh`, tested by `scripts/test_release_mode.py`).

- **Build only**, the dispatch default, builds the unsigned app.
- **Validate only** signs and notarizes the build and changes no releases or
  tags. It runs on a commit reachable from `main`.
- **Publish** with channel **release**, the default channel, creates
  `river-pilot/<build_id>` and points `river-pilot/latest` at it. A `release-*` tag pushed
  on a commit reachable from `main` does the same. Both can deliberately
  promote an older commit (rollback).
- **Publish** with channel **main** creates `river-pilot/main-<build_id>` and points
  `river-pilot/main` at it. Before writing releases and again before promotion, the
  publisher checks that the published build is an ancestor of the candidate,
  or the same commit. Older candidates exit without changing the pointer;
  diverged histories fail. When `AUTO_RELEASE_MAIN` is `"true"`, a push to
  `main` that publishes `main` then publishes `release` for the same commit
  with the same forward-only check on `river-pilot/latest`.

Publications of each channel are serialized, and jobs that publish the release
channel share a release-publication slot so a `main` auto-release and a manual
release publication cannot race on `river-pilot/latest`; PR checks and validation runs
use no publication group.

A build ID is the commit's UTC committer date and short SHA:
`260929-0d941e52`. Rerunning a commit keeps its ID. Release versions are
`0.0.0+<build_id>`; main versions are `0.0.0+<build_id>.main`. Both channels
reuse completed signed assets when retried and never overwrite published assets.

## Release provenance

Every desktop and daemon release publishes minisign-signed `SHA256SUMS`
(`SHA256SUMS.sig`) and GitHub SLSA build provenance attestations
(`actions/attest`, verifiable with
`gh attestation verify <file> --repo riverai-org/river-pilot`), and Android
releases publish `SHA256SUMS` and an attestation for `river-pilot-android.apk`.
