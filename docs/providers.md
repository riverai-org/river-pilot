# Connect a model

River Pilot runs your threads on the models you choose. It calls each model
provider's own API, with your key or a signed-in account, and nothing sits in
between. This page covers adding providers, the sign-ins a build may offer,
and how River Pilot handles provider errors, prompt caching and context windows.

## Add a provider

Open **Settings → Providers → Add provider** and pick one:

- **An API key** for OpenAI, Anthropic, Google, OpenRouter, Groq, DeepSeek,
  xAI, Together AI, Fireworks AI, Cerebras or Meta. OpenRouter alone reaches
  most vendors' models with one key.
- **Custom**: any OpenAI-compatible server, by its base URL and key.
- **A server on this machine**: Ollama or LM Studio.
- **A sign-in**, when your build includes one: a ChatGPT plan, a Claude
  account, or an OAuth account of your own ([below](#oauth-sign-in)).

River Pilot checks the provider by listing its models before it saves it, and the
models appear in the model picker (`⌘/`). Any number of providers can stand
side by side, and River Pilot works fully with nothing but your own keys.

You can also paste an API key into the sheet's search box. River Pilot knows
most vendors' keys by how they start, names the provider and adds it with
the key filled in. The key isn't shown or sent anywhere until you add it. If
River Pilot can't tell whose key it is, pick the provider and the key goes in
for you.

Before you add your first provider, **Settings → Providers** shows the same
choices as setup. You can sign in if your build offers it, pick a shortcut
such as **ChatGPT**, **Claude** or **Gemini**, or open **More providers**
for the full list.

The empty list and **Found on this computer** in the Add provider sheet
also offer connections that need nothing typed:

- **A server that is running**, such as Ollama. **Connect** adds it.
- **A key already in the environment** River Pilot started from, such as
  `GEMINI_API_KEY`. **Use it** reads the variable on each request and never
  copies the key. The provider's own step offers the same key first, as
  **Use `GEMINI_API_KEY` from your environment**, above the field a key is
  pasted into.

The composer's model list has a line over its models, **Add more
providers**, beside the logos of two providers that aren't connected yet. It
opens **Add provider**.
Dismiss it or use it and it doesn't come back.

In **Settings → Providers**, each provider is a row that says how it stands,
what is left of its account's usage, and how many models it has.
A row that needs something says what and offers the fix: **Sign in**,
**Replace key** or **Check again**. When any row needs you, a line over the
list says how many do.

Click a row to open the provider's page:

- its account or key, its name, and its base URL when it has one of its own;
- its models, with a search when there are many. The star beside a model
  starts new threads on it;
- the threads that use it;
- **Remove**.

**‹ Providers** at the top, or Escape, goes back to the list. **Refresh
providers** checks every provider again. If a refresh fails, River Pilot marks
the previous list as possibly out of date.

You can also choose the default model (`defaultModel`) in **Settings → Agent
→ Model for new threads**.

Removing a provider that threads use asks where each thread goes: the same
model on another provider when one lists it, else the first model there is.
You can choose another for each, or leave a thread without a model. New
threads move too when their model was the provider's own. If a thread can't
be moved, nothing is removed.

### OpenRouter

Choose **OpenRouter** under **Use an API key**, paste an [OpenRouter key](https://openrouter.ai/keys)
and click **Connect**. River Pilot checks the key against your account’s model
list, so your provider preferences and privacy settings apply. To read the key
from an environment variable that is not set yet, or one of another name, open
**Advanced** and select **Read the key from an environment variable**.

Search the picker for a model ID such as `openrouter/auto` or a variant such
as `:free`. In a configuration file, include the provider ID too:
`openrouter/openrouter/auto`. When OpenRouter supplies the default, River Pilot
prefers Auto Code if your account lists it. OpenRouter charges for the model
it routes to. River Pilot uses the listed context length when available unless
you [configure a window](#context-window). A larger window can keep more
input tokens in each request and cost more.

Requests to the preset’s OpenRouter API identify River Pilot by its public
repository URL, name and app categories for [OpenRouter’s rankings](https://openrouter.ai/docs/app-attribution).
These headers contain no account, thread or workspace identifiers. River Pilot
doesn’t add them when you change the API address to a proxy.

## Providers and models

A model is a provider and a model that provider serves, written
`<provider>/<model>`: `openai/gpt-5.5`, `anthropic/claude-opus-5-5`,
`openrouter/vendor/model`. River Pilot never guesses a provider from a model's
name. A model named without its provider, such as a default or a nickname an
agent passes, runs on the first provider, in the configured order, that lists
it (or on the only provider there is).

A provider is a base URL, the wire API it speaks, how its key travels, and
where the key comes from:

| Field        | Values                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `api`        | `responses` (Responses API), `messages` (Messages API), `interactions` (Gemini Interactions API), `chat` (Chat Completions, which most OpenAI-compatible servers speak)                                                                                                                                                                                                                                                            |
| `auth`       | `bearer` (`Authorization: Bearer`), `x-api-key`, `x-goog-api-key`                                                                                                                                                                                                                                                                                                                                                                  |
| `credential` | `none`, `env:VAR`, `file:PATH` (read on every request), `token:KEY` (stored), `session:ACCOUNT` (a signed-in account: one of `[signIns]`, see [OAuth sign-in](#oauth-sign-in), or `chatgpt` in a build with [ChatGPT sign-in](#chatgpt-sign-in))                                                                                                                                                                                   |
| `dialect`    | Flags for how the server reads requests beyond its wire API: `reasoningScope`, `reasoningText`, `lateToolOutputs` (`user` or `tool`), `messagePhases`, `cacheKey`, `cacheBreakpoints`, `annotations`, `hostedSearch`, the `efforts` its models take, a `quotaHeader` that marks an exhausted quota, further `anthropic-beta` flags a Messages server needs (`betas`), and the `usageRefusals` phrases that mark a spent paid usage |
| `models`     | Where its models come from: its own listing, an OpenAI-shaped listing at `url`, kept by `ownedBy`, `exceptOwnedBy` or id `prefixes`, plus `fixed` models it serves without listing them                                                                                                                                                                                                                                            |

**Settings → Providers** adds providers from presets: OpenAI, Anthropic,
Google, OpenRouter, Groq, DeepSeek, xAI, Together AI, Fireworks AI,
Cerebras, Meta, Ollama and LM Studio on this machine, **Custom** for any
OpenAI-compatible URL and key, and the sign-in presets. Presets are data, one
file each in `crates/core/presets/`. Until you save a provider list, River Pilot
starts with only the providers that are already set up: OpenRouter, OpenAI,
Anthropic and Google when `OPENROUTER_API_KEY`, `OPENAI_API_KEY`,
`ANTHROPIC_API_KEY` or `GEMINI_API_KEY` is set
and not empty in the environment that launches it, and, in a build with its
sign-in, ChatGPT when its account is signed in. With none of them, the list is
empty until you add a provider. A list you saved is kept as it is: remove a
row you do not use in Settings.

**Add provider** lists the presets by how they connect (sign in with an
account, an API key, a server of your own), with search. A step chosen from
the list has an arrow back to it. A sheet opened straight on one provider has
none, and Escape closes it. A sign-in preset
goes straight to its sign-in, and canceling it takes back what it added. A
key, local or custom preset asks only for what it needs, with its address,
name and an environment variable instead of a key under Advanced, and is
checked before it is saved: the host lists its models with the key given
(`check_provider`). The sheet shows the check as steps (reach the server,
check the key, list its models) and says at which one it stopped and why (a
key refused or not set, no model list at the address, a server out of
reach). A refused key that starts as another preset's keys do offers that
preset instead. Only a custom server can be saved without answering. When
the new provider's preset recommends a model, the sheet offers to start new
threads on it; threads you have keep their model. **Add another** then goes
back to the list, and **Done** closes the sheet.

A key preset's `keyPrefixes` says how its vendor's keys start, which is how a
pasted key names its provider. No prefix may start another preset's, so a key
names at most one. A vendor whose keys carry no mark of their own has none.
The host's `provider_presets` answer adds `keyInEnvironment` to a key preset
whose variable is set, without the value.

Each provider's row says how it stands (signed in, how many models it lists,
or what is wrong) and opens on a page of its settings. A preset's `icon`,
the `d` of one SVG path on a 24×24 grid, is its owner's logo there, drawn in
the text's color; every preset but the custom one, drawn as a server, has
one. A provider no preset made shows the logo of the preset whose base URL
it points at, else its name's first letter. Each logo's source and license
sit beside it in its preset file, and NOTICE lists them.

Providers add up: each one adds its models to the model picker, under its
own heading, and any number can stand side by side, more than one of a kind
too. Adding a preset again names the new providers apart (**OpenAI 2**), and
any provider can be renamed. Adding a sign-in preset again normally adds
another account. For ChatGPT and the River Pilot plan, **Add provider**
opens the existing account on this computer instead. Sign out there to
switch accounts. Accounts saved by earlier versions stay available.

At first run, the **Connect a provider** step offers a **Sign in to …** button
for each sign-in preset marked `firstRun`, then your own providers under a
line that says **More**, and chooses neither for you. A sign-in that comes with
a launch offer shows as a card that lists each model the offer gives at no
cost. A preset can also hold a promotion its service switches on later
(`[[offer.live]]`): while the service's answer offers every model the
promotion names, setup leads with those models, each on a card under its own
brand, and goes back to the standing offer when it does not. Your own providers are:

- what River Pilot found on this computer, as in **Add provider**;
- a button each for **ChatGPT**, **Claude** (the Anthropic preset) and
  **Gemini** (the Google preset), where the build offers them. Each opens
  **Add provider** on that provider, titled by the button's name. **ChatGPT**
  opens a choice between signing in with a ChatGPT account and an OpenAI API
  key, where the build offers both;
- the other providers added so far, a first-run sign-in's never among them;
- **More providers**, which opens its full list.

A provider that is connected keeps its button's place and size and shows a
tick instead of opening anything.

Adding a provider leaves the step where it is, so you can add several, and
**Continue** goes on with the ones there are. Signing in adds the preset's
sign-in and puts its providers ahead of the others. Once the account is signed in, the step comes back with it marked **Signed in** and your own providers still there to add. Either way only adds
providers, so the rest can be added later in **Settings → Providers**. A
provider that already answers when River Pilot first opens skips the step.
A sign-in from a shell
[keeps the model new threads use](#signing-in-with-a-code) instead.

Choose **Settings → Agent → Model for new threads**, or **New threads start
on** in **Settings → Providers**, to set `defaultModel`.
New threads keep that model even if the provider stops listing it. If it’s
unavailable, you can pick another model for one thread without changing the
default. If you edit `config.toml` directly, use an exact model ID, not a
nickname. Include the provider (`provider/model`) to pin `gpt-5.5` or
`claude-opus-5-5`. Older installers wrote those bare IDs even when you
hadn’t chosen a model, so River Pilot treats them as automatic.

If you haven’t chosen a model and no provider lists the built-in default,
River Pilot looks for a provider’s recommended model or another available
chat model. It doesn’t save that choice to `config.toml`.

If you haven’t chosen a model and the provider that your new threads were on
doesn’t answer after a restart, another provider that you’ve set up with a key
may take over, but not an account you’re signed in to. If only the account
answers, a thread you start stays on the model from before.

These are the starting entries in `config.toml`:

```toml
[[providers]]
id = "openai"
name = "OpenAI"
preset = "openai"
api = "responses"
baseUrl = "https://api.openai.com/v1"
auth = "bearer"
credential = "env:OPENAI_API_KEY"

[providers.dialect]
reasoningScope = "openai"
cacheBreakpoints = true
annotations = true
hostedSearch = true
efforts = ["low", "medium", "high", "xhigh"]

[[providers]]
id = "local"
name = "Local"
api = "chat"
baseUrl = "http://localhost:11434/v1"
credential = "none"
```

Keep keys out of checked-in config files: use `env:` or `file:`, or store
one in Settings, which shows only that a key is set. Settings from builds
before providers (`[openai]`, `[anthropic]`, `[meta]`, `[gemini]`,
`[codex]`) are ignored; set providers up afresh.

### Custom request headers

Some custom gateways require fixed request headers on every call (for example,
a routing or session header). Configure them in a separate
`api-keys/provider-headers.toml` file under your config folder, keyed by custom
provider ID under `[providers.<id>]`:

```toml
# ~/.config/river-pilot/config.toml
[[providers]]
id = "opencode-go"
name = "OpenCode Go"
preset = "custom"
api = "chat"
baseUrl = "https://opencode.ai/inference/go/openai/v1"
credential = "env:OPENCODE_GO_API_KEY"
```

```toml
# ~/.config/river-pilot/api-keys/provider-headers.toml
[providers.opencode-go]
origin = "https://opencode.ai"

[providers.opencode-go.headers]
x-opencode-session = "river-pilot"
```

`origin` binds those headers to that exact scheme, host, and port so reusing a
provider ID or changing a provider's URL in `config.toml` never sends old
secrets to a different address (add `modelsOrigin = "https://..."` if the
provider sets `models.url` on another origin).

`api-keys/provider-headers.toml` is kept separate from `config.toml` and placed
inside `api-keys/` for two reasons: older builds reject keys they do not
recognize inside `config.toml`, so keeping headers in their own file lets an
older version keep reading `config.toml` after a rollback; and header values
may be secrets, so storing them under `api-keys/` keeps them out of Settings,
`Debug` output, and client views, and ensures both current and older builds
block agents from reading or editing the file. Restrict its permissions on Unix
(`chmod 700 ~/.config/river-pilot/api-keys && chmod 600 ~/.config/river-pilot/api-keys/provider-headers.toml`).

Custom headers apply only to custom providers (`preset = "custom"` or no
preset), are sent with both completions and `GET /models`, and are preserved
when you save changes in Settings. If an entry's `origin` (or `modelsOrigin`)
is missing, malformed, or does not match the provider's address, River Pilot
sends no headers for that provider and shows a notice naming it. Headers
River Pilot or HTTP sets itself (`Authorization`, `Host`, `Content-Length`,
`Content-Type`, `Content-Encoding`, `User-Agent`, `x-api-key`, `x-goog-api-key`,
`anthropic-*`, `x-river-pilot-*`, and similar transport/protocol headers) are
refused, and built-in per-window or policy headers take precedence over custom
headers. Editing and saving `api-keys/provider-headers.toml` reloads it live.
Entries for a provider ID that is not in `config.toml` are ignored with a
warning; on a syntax or header mistake, River Pilot keeps its previous settings
and raises the settings notice until you fix and save the file again.

Reasoning stays tied to its source: a provider sends back only the reasoning
its `reasoningScope` made, so switching a thread from one provider to
another never sends one provider another's ciphertext. The ChatGPT and OpenAI
presets share a scope, so a thread moves between them freely. Gemini uses
`POST /v1beta/interactions`, `Api-Revision: 2026-05-20` and `store: false`;
Chat Completions providers get River Pilot's function tools and no hosted search.

A model can take other reasoning efforts than its provider's. A preset names
them by model id (`modelEfforts`), in place of its providers' `efforts`: the
Google preset, and the hosted sign-in's Gemini provider, give Gemini 4 Neon
and Hydrogen `low`, `medium`, `high` and `xhigh`, and leave every other
Gemini model at `low`, `medium` and `high`, as Google's
[thinking guide](https://ai.google.dev/gemini-api/docs/thinking) lists them.
The model picker offers each model the efforts it takes, and a thread whose
effort its model does not take, such as one at `xhigh` moved to Gemini 4
Carbon, sends `high` (or the highest the model takes) instead. A preset's
model efforts reach every provider it made, one saved before them too, and
are never written into `config.toml`, so an older build still loads it; a
provider set to take no effort still takes none, and a provider no preset
made takes its own `efforts` for every model.

## Choosing a model in the composer

The composer names the thread's model and reasoning effort; the context
window follows only when you chose one other than the model's default.
Click it for a short list: the five models you used last, the thread's own
first and checked, or the latest models while you have used none. While a
sign-in's offer runs, the models it is for stay above them under **Free**,
with four of the rest under **Recent**; the offer's chip on the composer opens this
list. A model its service badges **Free** stands under **Free** too. Clicking
one switches the thread at once, and dragging the slider under them sets
the effort. The list stays open so you can set both, and closes on Escape
or a click outside it. **All** opens the full model picker (`⌘/`), where
dated snapshots and superseded versions of a provider's models are folded
under **Older models**; search finds them either way.

## Promotions and pay as you go

Where a sign-in's service says how your account gets a model, the picker shows
it: a badge on a model under a promotion, with the day the promotion ends, and
**Pay as you go** on a model charged as you use it. The full picker says the
rest beside the list, such as a model included in your plan that is pay as you
go past the plan's limit. A preset names the field of its service's model
listing that says so (`modelOfferField`); a listing without it, or an offer
this build cannot read, shows nothing.

## Favorite models

In the model picker (`⌘/`), hover over a model to reveal its star button.
Starred models keep their stars visible and appear in Favorites above Recent,
in the order they were starred. Stars are also reachable by keyboard focus.
Favorites save immediately on this device, independently of Apply or Cancel.
For a typed model name, apply it first, then reopen the picker to star its
resolved model. This keeps nicknames out of the favorites list.
`⌘⇧/` (⌘?, `mod+shift+?`) cycles through only favorites, wrapping
to the first after the last; with no favorites it does nothing. Cycling preserves
supported effort and context settings and works in any thread state; while a turn
is running, the new choice takes effect on the next turn without interrupting it.

## ChatGPT sign-in

Only in a build whose `RIVER_PILOT_PROVIDER_SIGNIN` names `openai`
([Build-time settings](releasing.md#build-time-settings)); a plain build has
none of it. The ChatGPT preset runs OpenAI's models on a ChatGPT plan's own
quota through `https://chatgpt.com/backend-api/codex`, with the account River Pilot
signs in to (**Settings → Providers → ChatGPT → Sign in with ChatGPT**). The
sign-in uses the OAuth client the Codex CLI uses. The model picker offers the
preset's `fixed` models and, after them, the models the backend's own catalog
(`/models`) lists for the signed-in plan, so a model OpenAI adds appears
without a new River Pilot; while that catalog cannot be read, the fixed models
are offered alone. A ChatGPT provider kept
from such a build says, in a build without the sign-in, that it cannot be
used there.

## OAuth sign-in

A provider may use an account at any OAuth authorization server that
publishes RFC 8414 metadata for its issuer, with `credential =
"session:<account>"` and the sign-in under `[signIns.<account>]`:

```toml
[signIns.example]
name = "Example"
issuer = "https://auth.example.com/tenant"
clientId = "river-pilot"
# scopes = ["inference"]
```

A server that publishes no metadata is described instead, as a preset's
`[oauth]` does: `endpoints` (`authorization`, `token`, and optionally
`revocation`), a loopback `redirect` other than the default
(`http://localhost/callback`; the listener's port is added), a
`codeRedirect` page that shows the code to copy back, further
`authorizeParameters`, and `stateInTokenRequest` for a server that wants
`state` in the code exchange too.

**Settings → Providers → Sign in to …** opens the browser at the server's
authorization endpoint with the authorization code flow and PKCE (S256), and
the server redirects back to `http://127.0.0.1:<port>/auth/callback` on any
free port. For an attached host, the desktop receives that redirect and
passes the host only the code. River Pilot checks `state`, and the issuer the
redirect names (RFC 9207), before it exchanges the code. The session lives
in `sign-ins/<account>.json` in River Pilot's data directory, readable only by
you. Refresh tokens may rotate; the providers that share an account share
one refresh, which a provider asks for once when its server rejects a token
with `WWW-Authenticate: Bearer error="invalid_token"`. Sign-out removes the
session and revokes its refresh token (RFC 7009). Each host signs in for
itself.

If a server refuses to renew a session (`invalid_grant`), choose **Sign in
again** beside the expired session in the model picker. Finish in your browser
and the picker refreshes automatically. This works for the current host’s
accounts. You can also sign in from Settings or the card on Needs you. When the
refusal's `error_uri` is exactly the `appealUrl` of the preset the sign-in came
from, the account is blocked: they say that instead and link that page, and
River Pilot does not ask the server about the session again. It keeps the ended
session only to say so, until you sign out or sign in again. What the server
writes about the block is not shown. A session that ended while an older
River Pilot ran is asked about once more, as that version did not keep why.

### Signing in linked hosts

A server whose metadata lists token exchange (RFC 8693,
`urn:ietf:params:oauth:grant-type:token-exchange`) in
`grant_types_supported` also signs in the hosts this one is linked to
([Hosts](hosts.md)), with no prompt. When a link comes up, whenever one of
this host's sign-ins changes and works, and when a linked host's sign-in
changes, this host asks each linked host where it stands with that sign-in;
one that has no working session of it, and whose person did not sign it
out, gets one. The server makes it: this host exchanges its current access
token for a new session of the same account, named for the linked host
(`device_name`), and sends it over the link once. The linked host keeps it
as its own sign-in, in its own `sign-ins/<account>.json`, renews it and
signs out of it on its own, and adds the sign-in to its settings if it was
missing, with the providers of the preset it came from. No session file is
copied between hosts, and this host keeps nothing of what it sent.

A server, which runs `river-pilot-daemon`, stays on the model its new threads
were using, as when it is [signed in from a shell](#signing-in-with-a-code).
If nobody had chosen that model, **Settings → Hosts** names it once the server
is signed in, with the command to run there to use the account's instead. That
is news, not a setting: it goes when the server's model is changed, and when
its daemon restarts, which leaves the model as it is. A server with no
working model starts new threads on the account's. So does a desktop that a
linked host signs in, unless you chose its default: its window shows the model
before anything is sent.

Such a server is told each host's name with every sign-in and renewal
(`device_name`, which servers ignore as RFC 6749 3.2 has them do), so the
sessions it lists can be told apart. One that does not offer token
exchange, or answers it `unsupported_grant_type` as a server from before it
does, is asked again at the next link-up or sign-in change.

**Settings → Hosts** shows, under each linked host, what happened both
ways: "Signed vm-1 in to Example" with **Sign out**, which signs that host
out and revokes its session with the service. If that host is a server, its new
threads also move off the account's model, as with
[`sign-in sign-out`](#signing-in-with-a-code). It shows a failure too, with why
and **Try again**; and, on the host that was signed in, which host signed it in.
Its **Settings → Providers** says "Signed in by <host>".

The person's sign-out always wins. Each host keeps an epoch for each
sign-in, saved with its session and with the record of a sign-out: a
sign-out moves it on and forgets the session in one step, and every other
write of the session (a renewal, a sign-in, a session a linked host hands
over) is kept only if the epoch is still the one it began under, else
discarded and ended at the server. A linked host learns the epoch when it
asks where the host stands and sends it back with the session it makes, so
a sign-out made while it was making one wins too, even over the person's
own earlier word. A host they sign out, there or from here, is not signed
in again on its own until they sign in, there or with **Sign in** from
here. A session the server ends on its own, as when an administrator
revokes it, is not replaced on its own while this host's sign-in goes on:
Settings says it was ended at the server, with **Sign in again**. When the
person signs this host in anew (it signed out, and in again), its linked
hosts are signed in again with it, including one whose session an
administrator ended; to keep a host out, sign it out from here, or end
this host's sign-in at the server too. A
session a linked host refused, or one whose answer the link lost and the
host turns out not to hold, is revoked at the server, and one the server
could not be told to end yet is tried again at the next attempt. What a
server writes about a refusal is not kept: Settings says what its error
code means.

Only a host this one dials from `hosts.toml`, or one that dialed this one
over its own socket, ever gets a session. The socket is this account's
alone (mode 0600), and the daemon refuses any connection from another
account, root included, before it reads anything from it, so a host that
dials in is one the person reached as themselves. Only a daemon that says
it takes them (`linked_sign_in`) is sent one: a daemon from before is
never, and Settings says it runs an older River Pilot. A hand-off or a sign-out is never sent twice
over a link that dropped; the next attempt asks what became of it.

### Signing in with a code

A host no River Pilot window reaches, such as a server, signs in from a shell.
`river-pilot-daemon onboard doctor` prints the first command with the hosted
account this build has; for an account of your own, use its `[signIns]` name:

```sh
river-pilot-daemon sign-in code example      # prints a page, then reads the code
river-pilot-daemon sign-in status example
river-pilot-daemon sign-in sharing example   # what its service asks to share, and your answer
river-pilot-daemon sign-in default example   # start new threads on the account's model
river-pilot-daemon sign-in sign-out example
```

The page opens in any browser, on any device. It shows a code to paste back
into the terminal, and nowhere else. The code works once and for a few
minutes. A paste that can't be the whole code, such as one that lost its end
or was broken across lines, isn't sent. In a terminal, the command says what
was wrong and asks again, for the same link and in the same 10 minutes, up to
five pastes in all. A code that was sent and refused needs a new link: run the
command again. An account a preset signs in to needs no setup first: the sign-in
and the preset's providers are added once the server has accepted the code.
An attempt that is stopped, refused or left for 10 minutes before the server
has accepted the code changes nothing on the host. One that fails after that,
because its session can't be saved, can leave the account added but signed
out, and the model new threads were using saved as `defaultModel`. Either way,
running the command again starts a new one.

If the host already had a model for new threads, they stay on it. If you had
not chosen one, the sign-in saves the model they were using as `defaultModel`
before the account can be used, and adds the account's providers after your
own. The command names the model and, in a terminal, asks once whether to use
the account's instead; anything but `y` keeps yours. It doesn't ask if you
chose the default yourself, or if the account's models need data sharing you
declined. With the account's model it says whether what new threads send to it
is shared with the service, or may be, if the service didn't say. Without a
terminal it keeps the model and prints the `sign-in default` command that
changes it. That command refuses while the account's models need data sharing
that is off. A host with no working model starts new threads on the account's.
One whose own provider doesn't answer after a restart keeps the model that new
threads last started on, if its settings are still the same and it uses neither
a signed-in account nor a key written into `config.toml`.

`sign-in sign-out` moves new threads off the account's model if another
provider here has one. A `defaultModel` without its provider stays while
another provider here might serve it: one that needs a key or a sign-in, or
doesn't answer. To choose any other model, change `defaultModel` in the host's
`config.toml`; Settings on a linked computer changes only that computer's.

The server decides whether this works, by naming its page as
`code_redirect_uri` in its metadata. River Pilot takes only a page at the
issuer's own origin and under its path. A server that names none is said not
to support signing in from a terminal yet. The page shows
`<code>#<state>#<issuer>`, and River Pilot checks the state and the issuer
before it sends the code anywhere. Both requests name this host
(`device_name`), so the page can say which computer asks. To send another
name, set `device_name` in `authorizeParameters`; it then goes on every
request that names the host.

A sign-in may name its page itself, as `codeRedirect`; Settings then offers
**Sign in with a code** too. Such a page may leave out the issuer.

## Data sharing a provider offers

A sign-in preset that signs in through `[oauth]` may name where its
service offers data sharing, as `[sharing] url = "https://…"`. For each
signed-in account of such a preset, the host asks that URL with the
account's session as a Bearer token (`GET`), and the service answers
`{"offered", "enabled", "version", "revision", "epoch", "account", "email",
"title", "disclosure", "policy_url"}`: `version` names the words shown,
`revision` counts the account's recorded answers (0 when it never
answered), `epoch` is the service's opaque name for the state and
`account` its opaque id of the person, and `email` is shown beside the
provider's name. The host and the window keep each account's newest state,
by its sign-in here and then its revision, whatever order answers arrive in,
shown or not, until its provider is removed: an older answer never brings
back what a newer one changed or hid, and a new sign-in, by anyone, starts
afresh.

An offer (`offered`, with a version and a title) shows under **Settings →
Privacy → Shared with providers**, one switch per provider, in the
service's own words, with a link to its https policy, and checked only when
the service says it is on. Turning it on or off `PUT`s `{"enabled",
"version", "epoch", "account"}` as shown, for the sign-in it was shown to:
the host refuses an answer shown to an earlier sign-in before sending it,
and hands out the session's token, a refresh included, only for that
sign-in. The service answers with the state it now holds, or refuses an
answer to words, a state or a person it no longer holds (409), and then
the window shows what it holds, to answer again; nothing is sent again on
its own. Once after the account signs in, while it is off and unanswered, a
card asks, unchecked; **Continue** records the answer, off unless checked,
and a check given to words or a sign-in that change before then is cleared.
Sharing that is on while the service no longer offers it can still be
turned off there.

The answer may also carry a `notice`, a sentence on where the account's
sharing stands, and `stopped_on_upgrade`, true where a plan upgrade turned
sharing off and the user has not answered since. Whenever the service sends a
notice, it shows under the switch, whether sharing is on or off, except while
a choice is being saved. Where the service offers no sharing, as on a plan
that records nothing, it shows there alone, with nothing to turn on, and
neither setup nor the model menu asks.

On a host with no window, `river-pilot-daemon sign-in code <account>` asks the
same question in the terminal after the sign-in, in the same words: 1 shares,
2 does not, and Enter alone asks again. It asks only a person at a terminal;
otherwise, or when the input ends, sharing stays off and unanswered.
`river-pilot-daemon sign-in sharing <account>` shows the words and the answer.
`sign-in sharing <account> on` shows the words and asks the same question, every
time, so sharing is only ever turned on by someone who was just shown what is
shared; without a terminal it changes nothing and fails. `sign-in sharing
<account> off` turns it off at once, with or without a terminal.

An account not signed in, a service without the URL (404), an error or an
answer that is neither an offer nor sharing that is on, and has no `notice`,
shows nothing, quietly. Only this computer's user may read or answer it; an
answer given here is also noted, for its sign-in, in `provider-sharing.json`
in River Pilot's data directory, for a service that keeps no revision.

## Usage limits a provider reports

A sign-in preset that signs in through `[oauth]` may also name where its
service reports rolling usage limits, as `[limits] url = "https://…"`. For
each signed-in account of such a preset, the host reads that URL (`GET`) with
the account's session as a Bearer token. The service answers with
percentage-only windows (`id`, `label`, `used_percent`, `remaining_percent`,
optional RFC 3339 `resets_at`, optional `window_seconds`) and optional
`checked_at`, with no dollar amounts; labels containing `$` or malformed
percentages are rejected.

When a signed-in account receives one or more windows, the status bar shows a
compact meter pill (`usage_limits`) whose popover lists each window's
remaining percentage and reset time. Settings → Providers shows what is left
on that provider's row and the same meters on its page. Signed-out accounts, accounts with no
windows (`{"windows": []}`), and services without the route (`404`) hide the
widget completely. Only this computer's user may call `provider_limits`.
An agent reads a summary [of its own](#what-agents-can-see-of-your-accounts).
A [directly paired phone](phones.md#usage-on-android) can request a smaller,
read-only summary through `account_limits` without account identifiers.

## Invites a provider gives

A preset that signs in through `[oauth]` may name where its service keeps
each account's invite, as `[referral] url = "https://…"`. For each signed-in
account of such a preset, the host reads that URL (`GET`) with the account's
session as a Bearer token. The service decides whether the account has an
invite, what an invite gives, and how many friends count. River Pilot words
the invite from that answer and hard-codes none of its numbers:

| Field | Meaning |
| --- | --- |
| `enabled` | Whether the account has an invite now. `false` shows nothing, whatever else is sent. |
| `url`, `code` | The https link to share, and the code in it. |
| `joined`, `pending`, `cap` | Friends whose invite counted, friends who signed up and have not used the app enough yet, and how many friends can count. At `cap` the account can invite no one else. |
| `reward` | `percent` and `days`: the extra usage one invite gives, as a percentage, and for how long. |
| `inviter_rewarded` | Whether this account gets the reward too. When `false`, River Pilot says only what the friend gets. |
| `bonus` | `percent` and RFC 3339 `expires_at` of the extra usage the account holds now, or `null`. |
| `can_claim` | Whether the account may still enter a friend's code. |

Usage is a percentage throughout, as in [usage limits](#usage-limits-a-provider-reports):
never tokens or an amount of money.

The invite appears in four places, for every signed-in account that has one.
An account whose `joined` has reached `cap`, paid or not, is offered nothing in
any of them: only the bonus it still holds stays in the usage limits, and its
count of friends and bonus in Settings.

- **The composer.** A chip beside the model opens the invite: what sharing
  the link gives, the link with **Copy link**, how many friends joined, and
  the bonus held now. An [offer's chip](#choosing-a-model-in-the-composer)
  takes its place while one shows. **Hide from composer** removes the chip
  from this window and the ones opened after it; it comes back while one of
  the account's usage limits is reached. A thread on a linked host shows
  none, since that host's sign-ins are its own.
- **A reached limit.** The card on a turn the service refused with
  `429 quota_exhausted` offers **Copy invite link**, for an account that
  gets the reward itself.
- **The status bar's usage limits.** Under the meters: the bonus and the days
  it has left, or what an invite gives, with **Copy invite link**.
- **Settings → Providers**, on the provider's page: the same as the
  composer's, without the way to hide it.

**Have an invite code?** shows while `can_claim` is true, for someone who
installed River Pilot without following a friend's link. It takes the code, or
the link with the code as the last part of its path, and sends the code to
`claim` under the same URL (`POST {"code": "…"}`). The service answers with
the invite as it stands, or refuses with `invalid_code`, `not_eligible`,
`already_referred` or `self_referral`, and the form says which.

Nothing shows for a signed-out account, a service that answers
`enabled: false`, one without the route (`404`), or an answer that does not
read as an invite. While the service cannot be reached, the invite already
shown for the same sign-in stays. A window shows an invite only from a daemon
that names the `provider_referral` capability, so a window on an older
daemon, or an older window, shows none. Only this computer's user may call
`provider_referral` and `provider_referral_claim`. What an invite shares is
in [Privacy](privacy.md#invites).

## What agents can see of your accounts

An agent can ask River Pilot how much of your usage limits is left, as
percentages and reset times, and which models you can use (`read_providers`).
It gets no amounts of money, no account name and no key.

River Pilot keeps its own sign-ins and keys from agents: the sessions of the
accounts you signed in to, the API keys you saved, and the keys your other
computers and phones know this one by. This asks you nothing and no approval
setting changes it:

- **File tools** never open these files, however the path is written and through
  a symlink too, and a search leaves them out.
- **Shell commands** that name one of these files do not start. This guards
  against accidents. It is not a security boundary: a command runs as you, so a
  script that works out the path as it runs, or one that reads the whole folder
  above, can still open what you can open.

A key you keep elsewhere, such as in `config.toml`, a file of your own or an
environment variable, is not covered.

## When a provider refuses a request

A refusal from any provider whose body is shaped `{"error": {"code",
"message", "retryable", "retry_after_seconds"}}`, with a string `code` and
a boolean `retryable`, says itself whether trying again can help, and River Pilot
believes it before the status: `retryable: false` is tried once, even on a
5xx. `not_allowed`, `staff_check_failed`, `blocked`, `sharing_required` and
`terms_required` are final and put a card on Needs you. A `not_allowed`
card shows the server's `message`, when it gives one, and links the https
page in its `url`, when it gives one. A `sharing_required` card shows the
server's message and, for a sign-in preset that offers data sharing (see
[above](#data-sharing-a-provider-offers)), opens that provider's switch in
place, and otherwise links its `url`. A `terms_required` card shows the
server's message, offers **Sign in again**, which signs the account out and
in again so the server's sign-in page shows its terms, and links the terms
in its `url`. After either, send the thread a message to retry.
`quota_exhausted` (or another vendor quota code) means the account's quota
is spent, which is final rather than a rate limit, even on a 429; other
codes retry when `retryable` says so, after `Retry-After` or
`retry_after_seconds`, a 429 (such as `capacity_busy`) within the rate-limit
window. A turn that fails on any of them, at once (such as a final
`capacity_exhausted`) or once its retries run out, heads its error with the
server's `message`, the request, status and body below it. Spent quota and
`capacity_exhausted` failures also put a card on Needs you with **Open
Providers** so the user can add or switch providers.
Vendors' own error bodies carry no `retryable`, so their status decides. A
`quotaHeader` on a refusal also means the quota is spent. A refusal whose
message holds one of the dialect's `usageRefusals` means the account's paid
usage is spent or switched off: it is final, and Needs you shows the
server's own message, which says what to do.

## Model gateway outages

Behind a proxy that advertises HTTP/2 over ALPN but breaks HTTP/2 streams, set `http1Only = true` in `http.toml` beside `config.toml` to force HTTP/1.1 for that daemon (off by default; model requests apply live on reload, while sign-in and other long-lived clients apply on restart).

A request the model never got, or that the service turned away before any
answer, rides out an outage: DNS, a refused or timed-out connect, a TLS
handshake, an HTTP 408, and an HTTP 503 the service sends before any answer
(unless its body says `retryable: false`), `busy` or not. So does a sign-in server that cannot be
reached when a signed-in provider's token has to be renewed before the request
goes out. It is retried with exponential backoff and full jitter (each wait
picked at random up to 0.5 s doubling to 60 s, and at least any
`Retry-After`) for a wall-clock window, `harness.connectRetryMinutes` (30 by
default, long enough to ride out an outage like the 19-minute one of
2026-12-23, whose failures were 503s; 0 retries it like an answered failure,
four attempts over seconds). A 503 does not prove the model never got the
request, so a provider may do the work twice; it is meant for a service that
charges nothing for a request it answers with one. A provider whose preset
names a `repeatableHeader` has its 503s waited out only when they carry that
header; its unmarked 503s keep the four attempts of an answered failure, or
wait as a rate limit does when the body says the service is `busy`. A rate
limit met during an outage does not end the turn before the outage's window
does, except that a `Retry-After` longer than 600 s still ends it, as before.

The threads using one account share the wait for each model: while one asks
whether the model is back, the others wait until it gets an answer, fails or
is stopped, so an app sends one request at a time per model however many
threads wait, and one model's outage holds back no other. The thread stays
running and the transcript shows one live line, "Model service unavailable
since 23:16:04 · retrying in 40s · Stop to cancel or switch models", in place
of an error per attempt. Stop ends the wait at once. Each retry carries the
header `x-river-pilot-retry: outage` (`outage-last` on the try after which the
turn gives up), with no identifier, so the service can count the apps waiting
out an outage. Once the window runs out the thread fails. A thread whose window runs out
while another's request is out waits one more turn of the shared wait, and
sends its last try only if that turn lets it through, so it never adds a
request beside the one in flight. If it never
connected, one probe per endpoint resumes it when the endpoint answers again;
a service that kept answering 503 is not resumed that way, because its front
door answering does not show the model is back.

A 502 or 504 says a gateway lost or gave up on a request the model may have,
so it keeps the four attempts of an answered failure, as does a request whose
connection was made but that got no response headers (a read timeout or a
reset): its message says the provider's acceptance is unknown.

A request with images can also be too large to send in time. River Pilot sends such
a request in pieces and knows how much of it has gone out. On the Messages
API, when part of it is still unsent as the two-minute idle timeout passes, or
as the endpoint answers 408, River Pilot sends the request again without its images.
Each image becomes a note in its place, and the text around it still names the
image's file, so the agent can open the one it needs. A reply that is slow
after the whole request arrived, and a connection that breaks, are retried
with the images. For a timeout or a 408, the retry line gives the request's
size, its image count and how much of it was sent.

Once a request has gone through without its images, later requests leave the
same images out from the start and send any image added since, for as long as
the thread's session lasts. A history that compaction rewrote starts over, and
so does one whose request failed without its images too.

A request can also have more bytes than its service takes, mostly from images,
well before the thread fills the model's context window. A service can say its
limit in a header of its model list, `x-river-pilot-max-request-bytes`. Then
River Pilot measures each request as it would go out, and one over the limit
is not sent: the thread is compacted first, which keeps its newest messages and
their images, and only if it is still too large are its images left out, which
the thread then says. A service that states no limit is sent every request, and
an HTTP 413 from any provider starts the same recovery.

Each request carries the whole conversation, so a service can also say in its
model list that it takes compressed requests, with the header
`x-river-pilot-request-encoding: zstd`. Then River Pilot compresses request
bodies of 16 KiB and more on the Responses, Messages and Interactions APIs, and
sends them with `Content-Encoding: zstd`. The size limit above is still measured
before compression. If the service answers a compressed request with an HTTP 415,
River Pilot sends that request again uncompressed, and compresses no more until
it next reads the model list. Without the header, or with any other value,
nothing is compressed.

A rate limit or provider overload (HTTP 429 or 529, or an `overloaded_error`,
`rate_limit_error`, or `rate_limit_exceeded` stream event) is waited out for
up to 10 minutes. Each wait is the larger of exponential backoff (0.5 s
doubling to 60 s, with jitter) and any server `retry-after` plus 0–25% (at
least 0–1 s) of jitter, so threads that hit the same limit do not retry
together and a short `retry-after` never shortens the wait below that backoff.
The transcript shows "Rate limited since 05:00:15 · retrying · attempt 9 ·
in 12s", Stop ends the wait at once, and when the window runs out the turn
fails with how long it was rate limited and the attempt count. Other 5xx
answers and a stream that breaks mid-response keep the four-attempt budget.

When the window runs out, the turn fails with the outage's length and attempt
count, and the thread records `failedOn: gateway` with the endpoint it could
not reach. River Pilot then probes that endpoint — `GET /models`, every 60 s backing
off to 5 min; any HTTP answer counts — and when it answers, re-queues the
interrupted request of every thread that failed on it, persistent or not, for
its original caller, with the prompt "Model gateway was unreachable
23:16–23:43; resuming." Threads that failed for any other reason are left as
they are. A persistent thread's backoff tick still re-arms as a fallback; a
request already queued (the tick, a message sent while it was failed) starts
its turn instead of a second resume. On launch River Pilot resumes probing for any
thread left failed on a gateway. When it was the sign-in server that could not be
reached, that server is the one probed.

A turn that messages from other threads began, such as a captain reading its
workers' reports, answers no request, so there is none to re-queue: River Pilot
posts the thread that same prompt, and its turn starts again as it began.

Until then the error in the transcript has a **Retry** button, which resumes
the thread at once, on a daemon that lists the `resume_outage` capability.
Retry also makes every probe ask its server right away, and so does any
request that gets through after an outage, so a captain's workers come back
with it rather than at their next probe. Each still waits for its own server
to answer.

A thread whose request failed this way tells the thread that sent it that
River Pilot will resume it and that its reply will follow, so a captain does not
send the work again.

Watchers hear about these failures from the probe, not one at a time: each
probe interval, every subscriber watching any thread that failed on the
endpoint gets one `watch` digest listing the newly failed threads it watches
("Model gateway … unreachable: 3 watched threads failed (…). River Pilot will resume
them when it answers."), and one more when they are resumed. Failures with
other causes keep their per-thread digest.

## Prompt caching

Prompt caching follows each provider's contract:

- Gemini's implicit caching is enabled by default for stateless requests. River Pilot
  sends a stable system/tool prefix and full history; no cache flag or explicit
  cache resource is needed. Argon 4 requires at least 4,096 input tokens for
  eligibility. A cache hit is not guaranteed. River Pilot records `total_cached_tokens`
  and includes `total_thought_tokens` in generated-token usage.
- Claude thread requests use one-hour ephemeral cache breakpoints for system
  instructions and the last two user messages, including tool results. The
  system breakpoint also covers tool definitions earlier in the prompt.
  Cache-read and cache-write token counts are recorded separately.
- OpenAI Responses requests retain the per-thread `prompt_cache_key`. Signed
  in with ChatGPT, River Pilot also sends it as the `session-id` and `thread-id`
  headers, which the ChatGPT backend routes a conversation's cache by, as
  Codex does.
  From GPT-6.2 on, OpenAI appends top-level `instructions` after the input and
  never caches them, so for those models (`gpt-6.2` and later, on any
  Responses provider that serves them) the system prompt goes as the first
  developer message in `input` instead.
- Chat Completions servers cache by the prefix of `messages` and the tools,
  with no mark to send. OpenRouter, Fireworks AI and Cerebras also keep a
  conversation on the replica holding its cache by `prompt_cache_key`, so
  their presets set `chatCacheKey` and River Pilot sends the thread's id there,
  also from a provider saved before. The flag belongs to the preset, not to
  the dialect saved with each provider, so a configuration stays readable
  by older builds. Other Chat Completions providers get no key: a strict
  server refuses a field it does not know. A server that refuses the key by
  name gets the request again without it.

`crates/core/src/prompt_cache_tests.rs` holds River Pilot to these contracts. It
drives one growing conversation through the client of every preset provider
and fails when a request stops repeating the one before it byte for byte,
when the prompt reads the clock, when a signal above goes missing or a
provider's cached-token count stops being read, and when a preset gains a
provider or names a model that no row of its table covers.

Gemini compaction retains signed steps while clearing tool results. The text-only
fallback drops thoughts and calls together before starting a new context.
Provider changes omit foreign signed reasoning without deleting local history.
Gemini 3 and later check the first function call of each step in the current
turn (everything after the latest user input) for a thought signature and refuse
the request without one. Google documents the refusal as an HTTP 400; a streamed
request gets it as an `error` event with code `invalid_request`. Gemini signs
its calls with the thought step it streams ahead of them, but some calls have
none: another provider's, Gemini's own from a response with no thought (a model
that did not think), and the second step of a parallel run that a restart split
by giving each lost call its result right after it. A thread that reaches such a
call in Gemini's current turn would fail on every request, so each step of calls
with no signature of Gemini's own goes after a thought step carrying the dummy
signature Google documents for calls the API did not generate
(`skip_thought_signature_validator`,
[FAQ](https://ai.google.dev/gemini-api/docs/thought-signatures?generate-content=true#faqs)).
Google calls the dummy a last resort, as it degrades model performance
([Google Cloud](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/thinking/thought-signatures)).
River Pilot sends it ahead of every such step in the history, not only those in the
current turn: which turn is current changes as the thread goes on, and dropping
the dummy from a step once its turn is past would change an earlier part of the
request, so the next request would miss the prompt cache from there on. The
alternative, leaving it out where Gemini checks, is a refused request. The dummy
also reaches Gemini 2.5, which requires no signature. Steps Gemini signed go
exactly as received.
Automatic compaction uses token usage and local size estimates. Gemini context
errors have no verified structured discriminator; River Pilot does not infer a
context-limit error from the provider's wording. Compact manually before retrying
such an error.

Contracts: [Interactions](https://ai.google.dev/gemini-api/docs/interactions),
[thought signatures](https://ai.google.dev/gemini-api/docs/interactions/thinking),
and [prompt caching](https://ai.google.dev/gemini-api/docs/caching).

## Context window

Context window is separate from model and reasoning effort. The New Thread dialog
shows a tier picker when the model offers more than one size. Change an existing
thread through its **Context window** submenu or the model picker. The header shows
the effective size next to model and effort; changes apply on the next turn.

`warp.spawn` and `delegate` accept `context_window` in tokens. For example,
`model: "astra", context_window: 1000000` resolves to the reviewer's Astra,
`gpt-6-astra` (see [Model nicknames](#model-nicknames)), and selects its 1M
tier. Omit `context_window` to use the selected model's default, not the parent
thread's override. Unsupported sizes fail with the available tiers.

Set per-model tiers in `config.toml`. The first entry is the default. An exact
model ID wins over a `prefix*`; the longest matching prefix wins otherwise.
Optional `windows` entries map a tier to a provider header or API model ID without
changing the thread's model:

```toml
[models."gpt-6.2-astra"]
contextWindows = [272000, 1000000]

```

For provider-specific routing, `[models."<id>".windows."1000000"]` accepts
`header = "anthropic-beta: context-1m-2025-08-07"` or `modelId` with the provider's
actual API model ID. Neither changes the thread's model. A `modelId` tier is
sent the reasoning efforts that model takes, not the thread model's (see
[Providers and models](#providers-and-models)). Legacy global
`contextWindows` lists become fallback tiers and log one migration warning.

## Model nicknames

`warp.spawn`, `model`, and the model picker accept a listed model ID or a
case-insensitive fragment. An exact ID wins. If a fragment matches several
versions of one family, River Pilot selects the configured `[review] model` when it is
one of them, else the latest: `astra` gives `gpt-6-astra` while that is the
reviewer and `gpt-6.2-astra` otherwise. Matches across families fail with the
candidate IDs and the shortest fragments that select each one, checked against
the full model list. Another older version may need its exact ID.

A version is the longest trailing suffix matching `-[0-9]+([.-][0-9]+)*`, leaving
a nonempty family name. An ID without one may carry its version as its only
numeric segment after the first, as in `gpt-6.2-astra`: that segment is the
version and the rest, `gpt-*-astra`, the family. Family names compare
case-insensitively. Components are unsigned decimal integers, compared left to
right; a longer sequence wins when its preceding components are equal. Leading
zeroes do not change a component's value. A name with no version has version
zero. Trailing letters are not a version. Equal versions use the
lexicographically greatest ID to break the tie.

The model list still comes from the configured providers. If none can list its
models, the name is used as given. `warp.spawn` rejects a name with no match;
the model picker also accepts custom IDs.
