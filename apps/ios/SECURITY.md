# River Pilot iOS threat model

The phone drives the River Pilot it paired with: it sends prompts, stops turns,
approves tool calls and answers questions there. A phone paired with a
current River Pilot reaches it through Iroh: it dials the daemon's endpoint id, a
public key, and Iroh finds a direct path (the same Wi-Fi, Tailscale, a hole
punched through two NATs) or forwards the encrypted packets through a relay.
A phone paired before Iroh still connects straight to the address the user
chose, over pinned `wss://`, until it moves. The daemon side is in
`docs/phones.md` and `crates/core/src/phone_server.rs`. The Iroh connection,
handshake and pairing are in `crates/phone-client`, which the app reaches
through the `river-pilot-mobile-ffi` library (`RiverPilotKit/Iroh` wraps it); the older
path's protocol is in `crates/relay-protocol/src/direct.rs`, which
`RiverPilotKit/Direct` mirrors.

## Actors

| Actor | Wants | Has |
| --- | --- | --- |
| A stranger anywhere | reach the River Pilot, read transcripts | over a relay, nothing unless they know the endpoint id; on the daemon's network, or at a forwarded port, the endpoint id from the handshake |
| Someone who saw the QR code or link | pair their own phone | the code, for its ten minutes, if no phone used it first |
| A relay or lookup server, n0's or anyone's | read or change the traffic, follow the phone | both ends' addresses and endpoint ids, packet sizes and times |
| Someone on the path (rogue Wi-Fi, ARP or DNS spoofing) | read or change the traffic | the packets |
| A phone removed in Settings | keep using the River Pilot | its keys, the endpoint id, the address |
| A stolen, unlocked phone | everything the app can do | the app and its Keychain items |

## How a phone is admitted

1. **Off by default.** The daemon takes phones only after the user turns on
   **Allow phones to connect**. Turning it off closes every phone's
   connection, and ends a pairing waiting for Allow.
2. **Pairing.** River Pilot's Settings → Phones (or `river-pilot-daemon pair`) shows a QR
   code for a `river-pilot://pair?v=2…` link. The link carries the daemon's
   endpoint id, a one-time code of 32 random bytes, the daemon's id and
   name, and relay and address hints for the first dial only. The Camera app
   opens the link in River Pilot, or the user pastes it. A link another app opens
   (from a web page, say) pairs only after the user confirms a dialog naming
   the River Pilot and the start of its endpoint id. The app still takes a
   `v=1` link, a `wss://` address with its certificate pin, from a River Pilot
   before Iroh.
3. **The endpoint, pinned.** The QUIC handshake (TLS 1.3) authenticates both
   endpoint keys, and the app accepts only the endpoint id it paired with.
   There is no other trust and no fallback. The relays and lookup the phone
   dials with come only from the daemon's authenticated welcome, and later
   from the same session; the link's are hints.
4. **Device key.** On first pairing the app makes a P-256 key in the Secure
   Enclave: its private half never leaves the chip, and it authorizes every
   connection. The simulator, which has none, keeps a software key in the
   Keychain instead. The phone's Iroh transport key (Ed25519, which the
   Secure Enclave cannot hold) only lets the daemon tell its paired phones
   from strangers before the hello. On its own it opens nothing.
5. **Handshake.** On each connection the phone signs `"river-pilot-phone-v1" ‖ 0 ‖
   ekm` with its device key, where `ekm` is 32 bytes of that connection's
   TLS exporter, which only its two ends know. It sends the public key and
   the signature, plus the code and a name the first time. The daemon checks
   the signature against the exporter of the connection it holds, then
   either the code or its stored key for that phone. Nothing is served
   before its welcome. The client frames (calls, their results, events) that
   `RelayClient` reads follow on the same stream.
6. **Allow on the computer.** A code is not enough on its own, since with
   Iroh it works from anywhere. The computer asks "A phone that calls itself
   'iPhone 17 Pro' (iPhone) wants to connect. Allow it only if you just
   scanned this code, and it shows 418 207", and the phone shows "Confirm on
   Ada's Mac. It should show 418 207". Both ends compute the six digits from
   the connection's TLS exporter, so they match only for the phone on that
   connection. The phone waits with no deadline of its own. A drop
   meanwhile (a lock, a network change) dials again with the same code and
   key: the approval belongs to the device key, so it reattaches, with new
   digits. Going to the background ends nothing. The attempt does not
   outlive the app, though: one ended by the system or the user is not taken
   up again at the next launch, and the code is scanned anew. Only the
   user's Cancel ends the attempt on the computer too (4007). Deny, or the
   sheet closing, refuses the phone ("Refused on Ada's Mac"). A code two phones
   present while it waits for Allow is treated as leaked: both are refused
   ("Someone else used this code; make a new one") and the code closes.
   Unless it has Apple's user-assigned-device-name entitlement, which it does
   not, iOS tells an app only "iPhone" for the phone's name, so the claim
   names the model instead; the computer can rename the phone in its list.
7. **Lost welcome.** Pairing tries until the River Pilot answers or the user
   cancels. An attempt that gets no answer may still have paired, its
   welcome lost on the way, so the next attempt's code is refused with 4002.
   Only then, after an earlier attempt of the same pairing got no answer,
   does the app try once more with its key alone. A key-only attempt still
   needs a valid signature from a key the daemon holds as paired now: it
   never sends or reuses the code, and a revoked phone's key is refused with
   4001, which shows the code's refusal and pairs nothing.
8. **Revocation.** Settings → Phones lists paired phones; Revoke deletes the
   phone's row and closes its connections, on both paths, at once. **Forget**
   on a paired computer in **Settings → Computers** asks that daemon to remove
   this phone (`unpair`) and then forgets only that computer's pairing,
   per-endpoint transport key, and cached host state while leaving every other
   paired computer connected. A River Pilot that cannot be reached just then
   shows as gone at once, and the phone keeps a mark for it: it tells that
   River Pilot on each launch, return to the front and network change, with one
   dial with its key alone and then `unpair`, until the River Pilot answers or
   refuses the phone as not paired. A failed try waits for the next of those
   events, never for a timer. A new pairing with the same River Pilot drops its
   mark first, since that late `unpair` would remove the new pairing, which
   shares the device key. So the computer's list never keeps a phone that is
   gone. "Unpair every phone" on the desktop closes every phone the same way;
   no key changes. "Reset connection key" makes a new endpoint key and unpairs
   every phone: they hear 4001 with the reason `reset`, forget that pairing and
   say "River Pilot on Ada's Mac reset its connection key. Pair again."

## Moving from `wss://` to Iroh

A phone paired before Iroh moves by itself, and nobody pairs again:

1. It connects over today's pinned `wss://`, with the signed hello, as
   before. An updated computer's welcome there names its Iroh endpoint. That
   offer comes only inside the pinned TLS and after the phone's signed
   hello, so no one on the path can substitute another endpoint.
2. The phone dials that endpoint beside the `wss://` session, with the same
   device key and a new transport key, so the computer finds the same paired
   phone. The Iroh welcome must name the same computer and device, or
   nothing moves.
3. The session moves once no call is in flight. Nothing is failed or sent
   twice, and the `wss://` socket closes. Iroh comes first from then on. The
   `wss://` address and pin stay, for a computer rolled back.
4. When Iroh cannot get through, nothing changes: the phone stays on
   `wss://`, and tries again at the next network change. A `wss://`
   reconnect is not a retry, and nothing waits on a timer.
5. A phone that moved dials Iroh first. Only when Iroh reaches no path does
   it try today's pinned `wss://`, with the signed hello: never weaker than
   before. A refusal over Iroh (removed, phones off) stands; `wss://` is
   never a way around it. A `wss://` welcome reached that way makes `wss://`
   come first again. When the welcome offers no Iroh, the computer was rolled
   back, and the phone stays on `wss://` until a welcome offers it again.
   A welcome whose offer the app cannot read changes nothing either way.
6. An offer of another endpoint than the one the phone holds never re-points
   the pairing: that takes pairing again, as after a connection key reset.

## The threats

- **A stranger** who reaches the daemon gets a capped slot, a ten-second
  hello deadline and a refusal. Paired phones use a pool of their own, so
  strangers cannot lock them out. A stranger gets no calls, events or
  threads.
- **A stolen QR code or link** pairs nothing without the computer's Allow,
  for an attempt that shows matching digits. The code works once, for ten
  minutes; it is never logged or stored, by the daemon or by the app, which
  holds it only in memory until the welcome. A code two phones present is
  closed and reported as leaked.
- **Replay.** A signature covers one connection's TLS exporter, so a
  recorded hello fails on any other connection.
- **A relay, a lookup server, or someone on the path** sees QUIC with TLS
  1.3 to keys they don't hold. They can drop or delay traffic, and learn
  addresses, endpoint ids and timing. Since the phone's transport id and the
  daemon's endpoint id stay the same, a relay can link a phone's sessions
  over time. They can't read or change the traffic, impersonate either end,
  or learn the code, a key, a thread or a prompt. A wrong lookup answer, or
  a tampered relay hint, only makes a dial fail; the endpoint id is still
  checked in the handshake.
- **A removed phone** is cut off at once: its connections close with 4001,
  calls it had queued don't start, and any later hello, on either path, is
  refused. On that close, whether on a live connection or at a hello, the
  app forgets the pairing and its transport key, says the River Pilot removed it,
  and stops connecting. No key changes on the computer, and every other
  phone stays connected.
- **A stolen transport key** (a jailbroken phone, a forensic copy) gets at
  most a few unwelcomed slots and no access: every connection also needs a
  signature from that phone's Secure Enclave.
- **A stolen, unlocked phone** is still the user. Revoke it in Settings →
  Phones. Nothing in the app asks for Face ID.
- **Turning phones off** closes every phone with 4004. The app suspends only
  that computer's slot and stops retrying it, also on network changes, until
  the user selects it, taps **Try again**, or brings the app to the front
  again; other paired computers stay connected.
- **A River Pilot restarting or updating** closes with 4006; the app redials at
  once, and waits its backoff only if that fails.
- **Adding or re-pairing a River Pilot** dials with a new transport key on an
  independent pairing attempt without disturbing existing paired computers.
  Once welcomed, it promotes into `MultiRelay` with a monotonic slot token;
  when re-pairing the same computer, the replaced slot drains any buffered
  updates before closing, and delayed callbacks from the replaced slot are
  ignored.
- **Background pause:** after a short grace period in the background (or when
  iOS expires the background task), settled connections are sealed and drained
  before releasing their Iroh endpoints so multiple computers do not spin while
  backgrounded; an active pairing attempt waiting for Allow stays undisturbed.

## What the app stores

- **The device key:** a Secure Enclave key, kept in the Keychain as its
  sealed blob, which only this phone's Secure Enclave can use; on the
  simulator, the raw key. Both use
  `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`: never in a backup,
  never on another device. It is the phone's, shared across all paired
  computers: forgetting a River Pilot keeps it, and later pairings use it
  again.
- **The transport keys:** 32 bytes per paired daemon endpoint
  (`iroh-transport-key-<sha256(endpointId)>`), in the data-protection Keychain
  with the same protection, each living as long as its pairing (with the
  primary pairing's key mirrored to legacy `iroh-transport-key` for clean
  downgrade compatibility). The library holds each key in memory only while its
  endpoint runs, and none is ever logged.
- **The pairings:** the list of paired computers (`direct-pairings`) alongside
  a mirrored legacy single-pairing record (`direct-pairing`) and reconciliation
  snapshot (`direct-pairing-legacy-snapshot`) so downgrades that clear or
  replace the legacy entry reconcile cleanly on re-upgrade. Each entry holds
  its daemon endpoint id, relays, lookup and direct addresses of its latest
  welcome; on the older path, the address and pin; and the daemon's id and
  name. None of it is secret. It is kept beside the keys under the same
  protection so a backup restored on another phone carries no pairing without
  them.
- **A River Pilot forgotten while out of reach:** its pairing and transport key,
  moved into one mark under the same protection, until that River Pilot hears it.
- **No pairing code,** and no secret the daemon could replay: losing the
  phone leaks nothing that works from another device.

## App Transport Security

The app makes no ATS exception, and it needs none. Iroh runs in the
library, over its own UDP sockets, which ATS does not govern. The older
path uses Network framework (`NetworkWebSocketOpener`) for the same
reason: ATS does not let a URLSession delegate accept a self-signed
certificate for a domain name, and a phone reaches its River Pilot by name (a
Tailscale MagicDNS name, say) as often as by address. That transport
requires TLS 1.2 or later (the daemon speaks 1.3), and the pin is its only
trust.

## Local network

Reaching the computer on the Wi-Fi asks for iOS's Local Network permission
once (`NSLocalNetworkUsageDescription`). A Tailscale or WireGuard address
goes through the VPN instead. Iroh asks the home router to forward a port
(NAT-PMP and PCP) only on the Wi-Fi; its UPnP discovery needs Apple's
multicast entitlement, which the app does not have, so it is expected to
fail quietly. Whether it shows any prompt beyond Local Network is checked on
a real device before release.

## The cache on disk

The app keeps per-host cache files under `Library/Application Support/river-pilot-sync/`:
`<host id>.sidebar.json` for the thread list and `<host id>.sqlite` (`TurnCache`,
the `river-pilot-sync` crate) for cached turns, so a launch lists threads and
shows previously opened threads at once with no connection. Whole transcripts
stay in memory only.

- **What it holds:** the host's thread list rows (title, placement, status,
  and the first 160 bytes of the newest message), and the newest 3 turns of
  up to 30 threads the user opened. A turn holds prompts, messages, questions
  and a one-line summary of each run of tool calls, with no tool output.
  Every string is cut to 1 KiB.
- **The list as last shown:** `<host id>.sidebar.json` beside it holds the
  host's name and, for each thread the host's sidebar showed (or each
  non-retired thread on older daemons), its title, placement, position, warp,
  parent, status and unread flag, with the warps' names and colours, so a
  launch lists threads before it connects.
- **Size:** the open hosts' files share 1 GiB of rows. Settings → Cache shows
  the folder's size on disk; **Clear cache** deletes every file in it (and any
  leftover legacy `Library/Caches/river-pilot-sync` folder) and empties the
  open hosts' files through their connections, which then read the hosts' rows
  again. Nothing on the hosts changes.
- **Backups and durability:** none. The folder is marked
  `isExcludedFromBackup = true` so it stays out of iCloud and device backups,
  while `Application Support` is not purged by iOS under storage pressure and
  persists until **Clear cache** or forgetting the computer.
- **Protection:** `FileProtectionType.completeUntilFirstUserAuthentication`,
  set on the folder in `SavedSidebar.prepareDirectory` and inherited by every
  file made in it: unreadable from a restart until the first unlock, readable
  after it, locked or not.
- **Legacy migration:** on launch, if `Library/Caches/river-pilot-sync` exists
  and `Library/Application Support/river-pilot-sync` does not, the folder is
  moved in one atomic rename; if the rename fails or both folders exist (such as
  after a rollback and re-upgrade), both cache folders are deleted best-effort
  so the cache refills cleanly on the next snapshot without mixing histories.
- **What that changes:** a stolen unlocked phone already reads every thread
  through the app. A locked phone that has been unlocked since its last
  restart now also holds these rows at rest.
- **Capabilities:** `<host id>.sidebar.json` is saved for every host regardless
  of capabilities; a host without the `sync` and `turns` capabilities gets no
  `<host id>.sqlite` file.

## The outbox on disk

A message sent to a host that lists `commands` is written to
`Library/Application Support/river-pilot-outbox.json` (`Outbox`) before it is
sent, so a message sent with no connection is delivered when one returns,
even after the app is closed.

- **What it holds:** the full text of each message not yet delivered, with
  its host, thread, request id, command id and the time it was sent.
- **When an entry leaves:** when its host answers its `command`, when the
  thread's transcript or queue shows it, when the user deletes it, or when
  its thread is deleted. A message not delivered within 24 hours stays,
  shown as "Not sent", until the user retries or deletes it. A file that
  does not decode is moved aside to `river-pilot-outbox.json.unreadable-<time>`,
  and Settings reports where.
- **Backups:** none. The file is marked `isExcludedFromBackup`; iOS never
  purges `Application Support`, and Clear cache does not touch it.
- **Protection:** `completeUntilFirstUserAuthentication`, the class of the
  cache files.
- **A host without `commands`** gets no entry; its sends stay in memory as
  before.

## Sidebar order

The optional `sidebarOrder` capability adds lean `sidebarThreads` metadata
for visible owned and replicated threads on each display host. They come
only from the River Pilot this phone paired with. Sidebar batches contain no transcript
items or bodies. Full thread metadata still comes from the owner.

A thread's place in the order is read-only on the phone:
`Actor::RemoteControl` rejects `move_thread`. It accepts `move_warp` and
`update_warp`, which move a warp and change its name or colour, so the
phone's arrange sheet can reorder and rename warps on a host that advertises
`warpEdits`; desktop actions are unchanged. Older hosts remain readable
through their owned-thread snapshots. This adds no credentials or persistent
transcript cache; only the selected display host ID is stored in
`UserDefaults`.
