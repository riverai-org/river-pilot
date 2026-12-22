# Phones

The River Pilot iOS and Android apps drive a River Pilot daemon from a phone. They
connect over [Iroh](https://www.iroh.computer): QUIC between two Ed25519
endpoint keys, straight to the computer when the phone can reach it, and
through a relay when it can't. The relay passes encrypted packets and reads
none of them. This page covers the daemon's side. The protocol is in
`crates/relay-protocol/src/phone.rs`, the daemon's endpoint in `crates/net`,
the phone's in `crates/phone-client`, and each app's side in its own
security notes.

A computer that let phones in before Iroh keeps its older `wss://` listener
for the phones paired then, until they move (see
[Moving from wss://](#moving-from-wss)).

## Turning it on

It is off by default. While it is off, River Pilot runs no endpoint and contacts no
relay or lookup service. `connections.toml`, beside `config.toml`, holds the
settings:

```toml
phones = true          # Phones may connect; set by pairing one
relays = "public"      # "public" (n0.computer's), "none", or ["https://relay.example.com"]
lookup = "public"      # "public" (n0's DNS), "none", or "https://dns.example.com/pkarr"
listen = "all"         # "all" interfaces, or addresses such as ["100.101.102.103"]
port = 0               # UDP; 0 picks one at the first start and keeps it here
portMapping = false    # off by default; set true to ask the router to forward the port with listen = "all"
```

- **Relays.** `public` uses n0.computer's four public relays. You can run
  your own `iroh-relay` and name it, or choose `none`, so phones reach the
  computer only where they can reach it directly: the same network, Tailscale
  or another VPN. With relays, a phone first connects through one, then
  usually finds a direct path; on strict networks it stays relayed.
- **Lookup.** With `public` relays it defaults to `public` (n0's DNS);
  otherwise to `none`. The daemon publishes only its relay URL there, never
  its IP addresses. A phone uses lookup only to find which relay the
  computer is on now.
- **Listen.** `all` listens on every interface. A list of addresses, such
  as the machine's Tailscale address, keeps the UDP port off every other
  network. Relays work whatever this says.
- **Port mapping.** Off by default on both fresh and migrated installs.
  When explicitly turned on (`portMapping = true`, Settings → Phones →
  Advanced → Router port mapping, or
  `river-pilot-daemon phones enable --port-mapping on`) while listening on `all`,
  the endpoint asks the home router to forward its port (UPnP, NAT-PMP,
  PCP) so more phones can reach it directly. A list of addresses never asks
  the router for anything.
- **Port.** The first start asks the system for a free UDP port on each
  socket as it binds it, so no other program can take the port in between,
  and saves the first IPv4 socket's port, so phones that dial addresses
  directly, and firewall rules, keep working. On that first run, IPv6 or a
  further address may have a port of its own; phones dial the addresses
  the computer advertises, so they are unaffected. At the next start every
  socket binds the saved port, so those addresses change: a phone learns
  them at its next welcome, or from the push that tells connected phones
  new addresses, which is how a phone with relays off finds them. A saved
  port that another program holds is reported in Settings and by
  `river-pilot-daemon phones`, never swapped for another.

Settings' status line follows the endpoint as it reports itself, with no
timer: each home relay's connection (connecting, connected, or unreachable
with iroh's reason), and iroh's check of the network, whether UDP reaches
the internet over IPv4 and IPv6 and the public addresses it saw. Router port
mapping isn't shown: iroh 1.5 doesn't report it.

An endpoint that iroh ends by itself is replaced. When the machine's network
interfaces change, such as a container's coming or going, iroh closes each
UDP socket and binds it again. That bind fails if the address is gone for a
moment, or while anything else still holds the old socket, as a process the
daemon is starting does for an instant. With a relay the endpoint carries on
through it until a later bind works. With relays set to `none` it has
nothing left to receive on, and iroh shuts it down and never brings it back.
The daemon notices, logs it, and starts another with the same key on the
same port; phones dial again and find it. If the port or the address is not
free yet, Settings says so and the daemon tries again after 250 ms, then at
twice the wait each time up to 30 seconds, until the endpoint starts or the
settings change. No other failed start is retried on a timer.

Changing the relays or lookup tells every connected phone the new ones
first, then restarts the endpoint; phones come back at once. Turning phones
off closes every phone's connection with 4004, ends any pairing waiting for
Allow, and closes every open code. Pairings stay.

Headless: `river-pilot-daemon phones enable [--relays …] [--lookup …] [--listen …]
[--port …]`, and `river-pilot-daemon phones disable`.

## The connection key

The daemon's endpoint key, an Ed25519 key, is `iroh.key` in the data
directory: mode 0600, excluded from Time Machine, and never in a
`river-pilot-daemon snapshot` archive. Its public half, the endpoint id, is in
every pairing link; it is not a secret.

A phone accepts only the endpoint id it paired with, and the QUIC handshake
proves that key on every connection. **Reset connection key** (Settings →
Phones → Advanced, `phone_reset`) makes a new key, and a new `wss://`
certificate key, unpairs every phone, and records each removed device id in
`phone_direct_revocations` (so direct re-pairing via linked computers requires
a new interactive QR Allow, and existing direct pairings on linked computers
must still be removed there). Use it only if this computer's key file may have
been copied. A lost phone never needs it: disconnect that phone instead (below).

If a relay reports that another endpoint connected with this computer's id
(a copied data directory, a cloned VM, or a stolen key), Settings and
`river-pilot-daemon phones` say so and offer the reset.

## Pairing

**Pair a phone** (`phone_pair`, or `river-pilot-daemon pair`) opens a one-time code
and shows it as a QR code and a link:

```text
river-pilot://pair?v=2&node=<endpoint id>&relay=<url>&lookup=<public|url>&addr=<ip:port>&code=<b64url>&host=<id>&name=<name>
```

`relay`, `lookup` and `addr` are hints for the phone's first dial only. The
phone takes the computer's settings from the welcome it gets inside the
encrypted connection, never from the link.

The code is 32 random bytes. The daemon keeps only its SHA-256, in memory,
and never writes it to disk or a log:

- it stays good for 10 minutes, checked when it is used and when Allow is
  clicked;
- at most 4 codes are open at once; opening another drops the oldest;
- a restart, turning phones off, and a reset close them all.

A phone presenting the code does not pair yet: it waits for **Allow** on the
computer. Both show the same six digits, computed on each side from that
connection's TLS keys, so they match only for the phone on that connection.
Allow names the exact attempt it answers, so a click on a prompt that went
stale does nothing.

- **Deny**, or closing the sheet or Settings, refuses the phone and closes
  the code.
- **A second phone presenting a code that waits for Allow** ends both
  attempts and closes the code: it may have been seen by someone else.
- **The phone cancelling** (closing with 4007) ends its attempt and closes
  the code; the computer says the phone cancelled. Any other drop, such as
  the phone locking, keeps the attempt: the phone comes back with the same
  code and key, with new digits, and the prompt follows.

Settings shows the code until a phone presents it, then the prompt in its
place, with the digits first and the same size whatever the name, and asks
for the offer's state as it opens and once a second while it is open. It
never decides expiry by its own clock: it counts down the seconds the daemon
says are left (`remaining`), and when none are, it takes the code off the
screen and asks at once; the daemon's answer says expired, or shows a phone
that presented the code in time. With a phone waiting, the prompt stays, and
the daemon decides at the click whether the code expired. An expired code
keeps phones on no longer, though: where none is paired they go off, and the
phone that waits is told its code expired. Closing the sheet
or Settings, or the window going away, cancels the code.

`phone_pair` and `phone_pair_state` read an offer as `open` or
`awaitingApproval` (with the attempt, the name the phone gave, its model,
OS and app version, and the digits), each with `remaining`, the whole
seconds until the code expires by the daemon's clock; then, once settled,
as how it ended: `paired`, `expired` (unused for 10 minutes, or Allow
clicked too late), `denied` (from any window), `replaced` (dropped as the
fifth open code), `cancelled` (the phone's 4007), `leaked` (two phones on
one code), or `closed` (closed here: the sheet, phones off, a reset).
Settings says each in its own words, and never works one out from a clock.
`phone_allow` and `phone_deny` answer an attempt. A code opened from a
window on a linked host is answered from that window.

`river-pilot-daemon pair` prints the QR code and asks `Allow? [y/N]` for each
phone, in a terminal only: nothing typed before the prompt shows answers
it, and without `--json` it refuses input that is not a terminal, so
`yes | river-pilot-daemon pair` lets no phone in. `river-pilot-daemon pair --json`
prints the offer, then each change of its state as one JSON object per
line, and takes `allow` or `deny` on standard input for each attempt. An
answer counts once that attempt's state line is printed; one written
before that counts only if it names the attempt (`allow <attempt>`), and
one that names another attempt never does. The end of input denies.

## The handshake

Each connection goes through these steps:

1. **QUIC with TLS 1.3**, ALPN `river-pilot/phone/1`, authenticating both endpoint
   keys. At most 16 handshakes run at once, refused rather than queued. A
   paired phone's relayed handshakes have 4 places of their own, so
   strangers cannot take them. Each handshake and the hello after it get
   10 seconds in all.
2. **Direct sources** (not relayed) keep the older path's rule: 4 at once
   from one IPv4 address or IPv6 /64, and a source whose handshakes fail 8
   times is turned away for a minute. A direct source answers a stateless
   Retry first, so a spoofed address is never counted.
3. **Sorting.** A connection from a paired phone's transport key waits with
   paired phones (at most 4 unwelcomed per key); every other waits with
   strangers (at most 16). Until the welcome, a connection may open one
   stream and send 1 MiB in all.
4. **`hello`** from the phone: its device key, an ECDSA P-256 signature over
   `"river-pilot-phone-v1" ‖ 0 ‖ ekm`, where `ekm` is 32 bytes of this
   connection's TLS exporter, and its model, OS, app version and the public
   address it observes for itself. A first pairing adds the code and the
   name to list it under. The signature means nothing on any other
   connection.
5. **`welcome`**: the device id, this computer's relays, lookup and direct
   addresses, and, while it still serves the older path, where that is. Then
   the client frames follow, with no new size cap, answered by
   `remote_control::answer` as `Actor::RemoteControl`, plus `unpair`, with
   which a phone removes itself.

A refused connection is closed with one of these codes:

| Code | Means | The phone |
| --- | --- | --- |
| 4001 | not paired, revoked (`revoked`), or the key was reset (`reset`) | forgets the pairing |
| 4002 | pairing code expired, used or unknown | asks for a new code |
| 4003 | malformed hello or bad signature | shows the reason |
| 4004 | phones were turned off | stops retrying; says so |
| 4005 | denied on the computer (`denied`), or the code was used twice (`leaked`) | says so |
| 4006 | the daemon is restarting or updating | dials again at once |
| 4007 | (from the phone) it cancelled while waiting for Allow | |
| 1011 | try again | retries on its backoff |
| 1013 | fell behind, or replaced by a newer connection | reconnects and resyncs |

## Paired phones

Each paired phone is a row of `paired_phones`, kept on this computer only
and never replicated (`log::LOCAL`). Settings and `river-pilot-daemon phones` list
each one, most recently active first:

- its name, which the computer may rename (`phone_rename`), cleaned of
  control and format characters;
- what it is: platform, model, OS and app version, as its latest hello said;
  an older app says none;
- how it connects: Iroh direct, Iroh relayed through which relay, or the
  older `wss://` path;
- the address this computer saw: the direct path's address, or the TCP
  peer's for `wss://`, with its network: Tailscale, the local network, or
  the internet;
- the public address the phone reports for itself, always marked "reported
  by the phone": its word only, never checked or used for anything;
- when it was last active: "connected now", or when its last connection
  closed. These are written as a connection opens, moves to another path, and
  closes; no timer writes them.

`river-pilot-daemon phones --json` prints the same list, the reported address in a
field of its own, `reportedIp`: what the phone reported about itself, never
verified, as its name says. Every list a person reads (the `phones` table,
and Settings) marks it "reported by the phone".

## Usage on Android

At the top of **Settings**, tap a directly paired computer. **Usage** appears
below its connection details without changing the computer filter in the header.
Each supported provider shows the percentage left for each window and its reset
time in your time zone, when reported. ChatGPT can also report plan credits.
After a window resets, tap **Refresh** to check that computer again.
The phone never polls or saves the reading. Leaving the details screen,
disconnecting or changing accounts clears it.

Only a personal computer that advertises `accountLimits` serves `account_limits`.
A hub never proxies it. The `providers` array can include the built-in first-run
preset if its `[limits]` opts in with `phone = true`, and ChatGPT on builds
with that sign-in. A provider's `windows` is empty for no limits and `null`
when unavailable. Pool numbers stand in for service-defined names. The phone
receives no account identifiers, wallet data or saved resets and cannot redeem
credits.

## Unpairing one phone is enough

**Disconnect** (`phone_revoke`, or `river-pilot-daemon phones revoke <id>`) deletes the
phone's row in one transaction, so no hello with its key is taken on either
path from then on, and closes its connections on both paths with 4001 at
once, ahead of anything they had queued. Calls of its that had not started
are dropped, a pairing of its waiting for Allow ends, and its transport key
is forgotten, so its later connections wait with strangers and are refused.

No key changes: nothing is shared between phones, or between a phone and the
computer. Each phone's key is its own, in its own chip; other phones hold
only this computer's public id. Every other phone stays connected.

**Re-pairing** after a phone was revoked here needs a new interactive QR code
and Allow. Each row carries a pairing generation, and a connection remembers
the one it was welcomed under: `unpair` and a transport key change act only on
that generation's row, and pairing again closes that phone's connections from
before with 4001. A late `unpair` from a forgotten pairing never removes a new
one.

**Direct pairing via a linked personal computer** (`direct_pair` on the hub,
`Request::PhonePairOffer` on the peer, capabilities `phone_pair_offer` and
`phone_pair_reissue`, surfaced on proxied snapshots as `directPair` and
`directPairRecoverable`): a phone
already paired with a personal hub can request a short-lived (120 s),
single-use, device-key-bound `v=2` offer from a directly linked personal peer
unless phones were explicitly turned off there (`phones =
false`, written by the switch earlier builds had in Settings → Phones, by
`river-pilot-daemon phones disable` including on a fresh install, or by an
earlier build that saved `connections.toml` while phones were off). When
`connections.phones` is unset (no `connections.toml` or no `phones` key) and
every guard passes, the peer enables phones on demand, registers
`river-pilot/phone/1` live on any running host-link endpoint without dropping
existing host links, and issues the offer; once no code is open and no phone
is paired, `connections.phones` goes back to unset. An unlinked computer with
phones unset still exposes no phone listener. The hub looks up the caller's
live `paired_phones` row and sends only that validated P-256 public key (never
trusting phone-supplied keys or hosts); the peer keeps key-bound offers in a
dedicated pool (16 global, 4 per calling peer, deduplicated per `(peer, key)`)
isolated from the 4-slot interactive QR pool. Redemption compares the phone's
device public key against the bound key in constant time, verifies its live
TLS-exporter P-256 signature, and welcomes immediately without clicking Allow,
recording `pairedVia` (resolved to the peer's current name in Settings →
Phones). Any key mismatch permanently closes the offer as `leaked`. If the phone
is already paired with the peer under the same device key (for instance, when it
missed `Welcome` before saving the pairing), `direct_pair` runs every guard and
re-issues a key-bound offer whose redemption preserves the existing row and live
sessions untouched; a different key colliding with that device id is refused. Shared daemons
are excluded at all three layers (`phone_pair_offer` and `phone_pair_reissue`
are in `PEER_ONLY_CAPABILITIES`, hubs refuse shared hubs and shared targets, and
peers refuse shared self or shared callers), and offers are strictly single-hop
(never routed or forwarded).

**Independent revocation across computers:** each computer owns its own
`paired_phones` row so direct connections work while other computers are
offline. Unpairing a phone on one computer does not automatically remove its
direct pairing on linked computers — remove it in each computer's Phones
settings too. Revoking a phone (`phone_revoke`, `phone_unpair_all`, or
`phone_reset`) on a computer durably records its device id in the local-only
`phone_direct_revocations` table (`log::LOCAL`; kept across local-history
resets, cleared on full reset) in the same SQLite transaction, blocking silent
direct re-pairing across daemon restarts and updates with no count cap until
manually allowed again via interactive QR pairing. An `AFTER DELETE ON
paired_phones` trigger ensures revocations performed by an older rolled-back
binary are recorded too; on the current build, phone-initiated `unpair` stays
non-revoking, while an older binary running `unpair` during a rollback records a
revocation fail-safe (manual QR re-pairing still works).

**Disconnect every phone…** (`phone_unpair_all`) deletes every row and records every
removed device id in `phone_direct_revocations` in one transaction, and closes
every phone with 4001; it changes no key.

**Phones with none paired:** the daemon takes `connections.phones` from `true`
back to unset once no phone is paired and no code is open. It checks after every
way a phone goes (`phone_revoke`, `phone_unpair_all`, `phone_reset`, and the
phone's own `unpair`), when a window asks (`phone_rest`), and when a code opened
with `rest: true` ends. The check and the write hold the lock every settings
change and every new code takes, so one window closing its code never ends
another's. A code from `river-pilot-daemon pair` does not set `rest`, and an
explicit `false` stays.

## Moving from wss://

On a computer that let phones in before Iroh, the first start of an updated
daemon turns `phones.toml` into `connections.toml`: phones stay on or off as
they were, on the same port, at the addresses `phones.toml`'s address stood
for, now with n0.computer's public relays and lookup, and with router port
mapping off, since the older connection never asked the router for
anything. Every pairing stays. Settings then says once that relays are on,
what they see, and how to turn them off.

When `phones.toml`'s address is a name that does not resolve at that
start, the move waits until it does, with phones on or off, since `listen`
needs the addresses it stands for; it never falls back to every interface.
Until then the new settings cannot be changed (a change is refused, saying
what the move waits for), so nothing turns phones off or listens wider than
chosen. Only `phones.toml`'s switch acts: turned on, the older connection
runs again, and the move runs once the listener resolves the name. For a
name that is gone for good, `phone_migrate` runs the move at once, with the
addresses (or `all`) the user chooses, and port mapping off.

The `wss://` listener stays at the address `phones.toml` names, with the
same certificate key. It serves the phones paired before exactly as it did,
refuses pairing claims (new phones pair over Iroh), and its welcome gains an
`iroh` field: the endpoint id, relays, lookup and direct addresses. An app
that knows the field dials there, signs the same chip key, and moves; an
older app ignores it. `phones.toml`'s `enabled` follows `connections.toml`'s
`phones`, unset included, so a build from before Iroh, which reads only
`phones.toml`, never turns on after a rollback what was turned off, or what
went off with no phone paired.

| Phone app | Computer | What happens |
| --- | --- | --- |
| Older | Updated | Served over `wss://` as before |
| Updated | Older | Works over `wss://`; moves once the computer is updated |
| Updated | Updated | Moves to Iroh on its next connection, with no user action |
| Moved to Iroh | Rolled back | Uses `wss://` again; moves again once updated |
| First paired over Iroh, listening on chosen addresses | Rolled back | Uses the `wss://` fallback; moves again once updated |
| First paired over Iroh, listening on every network | Rolled back | Pairs again |
| Paired over `wss://` during a rollback | Updated again | Served over `wss://` at `phones.toml`'s address, and offered Iroh |

### A rollback on a computer that never served `wss://`

A computer that never served `wss://` (it never used `phones.toml`, so it
neither waits to move nor moved) provides for a rollback to a build from
before Iroh when its `listen` is a list of addresses the user chose. As a
phone pairs over Iroh, and whenever the addresses, the port or the phones'
switch change while a phone is paired, it writes `phones.toml` with the
three fields such a build reads (`enabled` as phones are now, one of the
chosen addresses, and the endpoint's port), makes the phone TLS key, and
tells each phone in its welcome (`fallback{url, pin}`) where that build
would serve `wss://` and the key's pin. The address is this machine's
MagicDNS name when the list is exactly its Tailscale addresses, the one
address when there is one, or else the first IPv4 address: never one outside
the list. A MagicDNS name stands for whatever Tailscale addresses the
machine has when the older build resolves it after a rollback. This build
never serves that `phones.toml`: it serves `wss://` only while the move
waits, or once a move wrote its marker (`connections.moved`). After a
rollback, that build listens there and serves the phones over `wss://` with
their rows, and nobody pairs again; the apps dial the fallback only when
Iroh fails.

A phone the older build pairs over `wss://` during the rollback gets a row
of that build's own, with no transport key, which no pairing over Iroh
lacks. After the update, a computer that has `connections.toml`, no move's
marker and such a row writes the marker (at its start and after each
settings change), so this build serves `wss://` again at `phones.toml`'s
address: the one it provided, or the one the user set in the older build's
Settings. The phone is welcomed there, offered Iroh, and moves. A row whose
transport key another phone took keeps its pairing id, so it never marks
the computer. A store from before Iroh restored here from a snapshot marks
it too: the listener is still at an address the user chose, and those
phones pinned the other machine's certificate, so none of them gets in.

A computer listening on every network, as a fresh install does, provides
nothing: no `phones.toml`, no TLS key, no fallback. Any address would be one
the user never chose for a `wss://` listener, so a phone first paired over
Iroh there pairs again after a rollback. Confirmed by the maintainer, Nov
30, 2026.

## Threat model

| Threat | What stops it |
| --- | --- |
| A stranger reaching the daemon | Over a relay it needs the endpoint id. Anyone who reaches the UDP port directly learns the id from the handshake, gets a capped stranger place, 10 s and a refusal; direct sources also meet the per-source limit and strikes. With relays off, many addresses that reach the port can keep paired phones out while they keep it up, as with the older listener; `listen` keeps the port off networks you don't want it on. |
| A stolen QR code or link | Single use, 10 minutes, held only as a hash, compared in constant time, never logged. And someone must click Allow on the computer for an attempt showing matching digits. A code two phones used is closed and reported. |
| A stolen direct-pairing link | Single use, 120 s TTL, dedicated bounded pool (16 global, 4 per peer, isolated from QR offers), held only as a SHA-256 hash, never logged, and bound to the paired phone's P-256 key (verified in constant time after TLS-exporter signature check). Any key mismatch permanently closes the offer as `leaked`. Shared daemons are excluded at all three layers (`PEER_ONLY_CAPABILITIES`, hub, and peer) and offers are strictly 1-hop. |
| A replayed hello | The signature covers this connection's TLS exporter, so it fails on any other. |
| A malicious relay or network | TLS 1.3 to both endpoint keys: it can drop or delay traffic, and see addresses and timing, never content. |
| A tampered relay hint in a link | The endpoint id is still proved in the handshake, and the phone takes relay settings only from the welcome. |
| A stolen phone transport key | At most 4 unwelcomed places and no access: every connection also needs the device-key signature from that phone's chip. |
| A stolen `iroh.key` | Others can pose as this computer to its phones. Mode 0600, kept out of backups and snapshots, the duplicate-key warning, and Reset connection key. |
| A revoked phone | Its row is gone: refused on both paths, its live connections closed at once, and computer-side revocation durably records the device id in local `phone_direct_revocations` (uncapped, surviving restarts and updates) to block silent direct re-pairing via linked computers until manual QR Allow. Remove it from linked computers too to stop proxied access through those hubs. |
| A stolen, unlocked phone | Not stopped: it is the user, within what a phone may do. Disconnect it. |

The daemon's log never holds codes, keys, exporter values or signatures. It
has one line per phone connection, opened and closed, with the device id and
the paths it used, and each pairing's outcome. iroh's own lines are logged at
warn and above, without its routine ones, or all of them when the log runs
at debug.

There is no push: a phone hears from River Pilot only while its app is connected.
