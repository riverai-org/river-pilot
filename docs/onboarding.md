# Onboarding: first five minutes

River Pilot's public first-run path has one status contract, exposed by
`river-pilot-daemon onboard doctor`, and four setup tasks:

1. **Model provider** — sign in to a hosted account (from a shell, with the
   `sign-in code` command `onboard doctor` prints), or add at least one of
   OpenAI, Anthropic, or OpenRouter.
   River Pilot validates the key by listing models before it saves the provider. A
   typed key is moved into the profile secret store (Keychain on macOS); the
   config file keeps only a non-secret `session:<profile-provider>` handle.
2. **GitHub** — optional. Skip it during first run, or install GitHub CLI
   (`gh`) and run `gh auth login` later for PR tools;
   `river-pilot-daemon onboard doctor` verifies `gh` when present.
3. **Workspace** — the desktop app sets up a folder for new threads automatically.
   In the CLI, choose one with `onboard workspace`.
4. **First thread** — start a new thread or import recent sessions on desktop.
   The CLI demo script starts a thread that creates `hello-river-pilot.txt` with the
   line `River Pilot onboarding works.`

The desktop first launch is one wizard: Connect → Appearance → First thread, where
recent Claude Code and Codex sessions can be brought over instead. The window's own Back, in
the title bar or on its shortcut, goes back one step. The wizard has the window to itself: the
thread list and a nearly full disk's card wait until it is over.
The CLI sets the same durable state with `sign-in code`, `onboard provider`,
`onboard workspace`, and `onboard doctor`; create the first thread with
`river-pilot-daemon cli thread new ...` after the doctor is clean enough for your
workflow.

Failure copy is action-oriented: it tells you the next command or Settings pane
to use. Skipping optional GitHub CLI setup leaves River Pilot usable.

## Data sharing

If your provider asks you to share conversations, review its notice before
opting in. Choose **Set up later** to leave sharing off, or change your choice
in **Settings → Privacy**. Some free models require sharing.

[Compare the previous and current data sharing prompts](assets/data-sharing.png)

## CLI quickstart

To use a hosted account, run the `sign-in code` command that `river-pilot-daemon
onboard doctor` prints, with the daemon running. It prints a page to open on
any device, then reads the code the page shows
([Signing in with a code](providers.md#signing-in-with-a-code)).

To use a key of your own instead, use stdin for API keys so they do not enter
shell history:

```sh
read -rsp 'OpenAI API key: ' OPENAI_KEY; printf '\n'
printf '%s' "$OPENAI_KEY" | river-pilot-daemon onboard provider openai --key-stdin
unset OPENAI_KEY
```

Anthropic and OpenRouter are the same shape:

```sh
printf '%s' "$ANTHROPIC_API_KEY" | river-pilot-daemon onboard provider anthropic --key-stdin
printf '%s' "$OPENROUTER_API_KEY" | river-pilot-daemon onboard provider openrouter --key-stdin
```

Set the default workspace and check the whole flow:

```sh
river-pilot-daemon onboard workspace ~/code
river-pilot-daemon onboard doctor
```

Optionally, for GitHub PR tools, sign in with GitHub CLI and rerun the doctor:

```sh
gh auth login --scopes repo,read:org
gh auth status --active
river-pilot-daemon onboard doctor
```

## Desktop first launch

<details>
<summary>See the full setup flow in the Mac theme</summary>

![Connect a provider, preview the Mac theme, then start a thread or import recent sessions.](assets/onboarding-flow.png)

</details>

River Pilot starts at **Connect**. Sign in, add a provider, or choose **Set up later**.
If a provider already works, River Pilot goes straight to **Appearance**.
It creates `~/River Pilot` for new threads
unless you opened a project or already have a default working folder. Change
it later in **Settings**. If setup can’t create the folder, choose another one.

For repository work, the agent looks for an existing checkout first. If you ask
it to clone a repository, it uses a separate project folder unless you specify
another location.

Hover over a theme or focus it with the keyboard to preview the sidebar and
conversation. Select it to apply it, then choose **Continue**. You can add another provider later from
**Add provider** in the local model selector or from **Settings → Providers**.
River Pilot checks API keys by listing the provider's models before saving.

On the last step, **Start new** opens an empty thread in your working folder.
If you have recent sessions, you can select **Import sessions**
instead. Choose which sessions to bring over, then click **Continue**. Each
session opens as a thread in its original folder.

## Isolated rehearsal profile

`RIVER_PILOT_HOME` points River Pilot at an isolated profile. Under that directory River Pilot
keeps:

- `config/config.toml` and `config/hosts.toml`
- `data/` for the thread store, archive, identities, and local credentials
- `state/` for daemon state and logs
- `run/daemon.sock` for the profile's daemon socket

Because the socket, store, config, and provider handles live under the scratch
profile, a rehearsal cannot mix with your live threads or config. The demo script
records only the PIDs it starts and verifies a per-run owner tag before stopping
them; on Linux it also verifies the process environment through `/proc`, and on
macOS it uses the tagged process command line because `/proc` is unavailable.

Run the offline five-minute demo from the repository root:

```sh
scripts/onboarding-demo.sh --wipe
```

The script:

1. stops the selected scratch profile before `--wipe` deletes anything;
2. creates `.onboarding-demo/` unless `RIVER_PILOT_HOME` names another directory; on
   macOS, if the checkout path is too long for a Unix socket, it automatically
   uses `/tmp/river-pilot-onboarding-demo-$(id -u)` instead;
3. starts the offline model fixture from `apps/desktop/tests/fake-responses.mjs`;
4. writes a scratch `config.toml` that points the OpenAI preset at that local
   fixture with no credential;
5. starts an isolated daemon with `RIVER_PILOT_HOME`;
6. creates the first thread with the onboarding success prompt; and
7. stops the demo daemon and keeps the fixture running so the desktop app can
   start its own daemon against the same provider until you stop and wipe it.

Expected output includes these lines:

```text
River Pilot onboarding demo profile
1/4 Doctor before start
2/4 Starting isolated daemon
3/4 Creating first thread and waiting for the success reply
4/4 Expected result
    River Pilot onboarding works.
```

To rehearse the desktop app against the same scratch profile, copy the
`RIVER_PILOT_HOME=...` path printed by the script. On Linux that is usually
`$PWD/.onboarding-demo`; on macOS it may be `/tmp/river-pilot-onboarding-demo-$(id -u)`
when the checkout path is too long for a Unix socket:

```sh
RIVER_PILOT_HOME=<printed RIVER_PILOT_HOME path> pnpm --dir apps/desktop run dev
```

To stop and wipe the demo profile, use the same printed path:

```sh
RIVER_PILOT_HOME=<printed RIVER_PILOT_HOME path> scripts/onboarding-demo.sh --stop
rm -rf <printed RIVER_PILOT_HOME path>
```

For a non-interactive validation run that cleans up automatically, use:

```sh
scripts/onboarding-demo.sh --wipe --stop-after
```

The script records a demo-owner token and refuses to signal a recorded process
unless it first verifies that process belongs to this scratch profile. It never
signals a parent process or kills by pattern.

## Real-provider rehearsal

Use the same profile contract, but add a real provider instead of the offline
fixture:

```sh
export RIVER_PILOT_HOME=$PWD/.onboarding-real
mkdir -p "$RIVER_PILOT_HOME"
printf '%s' "$OPENAI_API_KEY" | cargo run -q -p river-pilot-daemon -- onboard provider openai --key-stdin
cargo run -q -p river-pilot-daemon -- onboard workspace "$PWD"
cargo run -q -p river-pilot-daemon -- onboard doctor
```

Then start the desktop app with the same `RIVER_PILOT_HOME`. To start over, stop the
daemon for that profile and remove the directory.
