# River Pilot Android threat model

The Android app drives the River Pilot it paired with, as the iPhone app does. A
phone paired with a current River Pilot reaches it through Iroh: it dials the
daemon's endpoint id, a public key, and Iroh finds a direct path (the same
Wi-Fi, Tailscale, a hole punched through two NATs) or forwards the encrypted
packets through a relay. A phone paired before Iroh still connects straight
to the address the user chose, over pinned `wss://`. The actors, the pairing,
the handshake and the threats are the iPhone app's
([`../ios/SECURITY.md`](../ios/SECURITY.md)); the daemon side is in
`docs/phones.md`. The Iroh connection, handshake and pairing are in
`crates/phone-client`, which the app reaches through the `river-pilot-mobile-ffi`
library (`kit/.../Iroh.kt` wraps it). This file covers what differs on
Android.

## How a phone is admitted

- **Pairing link.** A `river-pilot://pair?v=2…` link carries the daemon's endpoint
  id, a one-time code of 32 random bytes, the daemon's id and name, and relay
  and address hints for the first dial only. A `v=1` link from a River Pilot before
  Iroh carries a `wss://` address and the SHA-256 of its certificate's
  SubjectPublicKeyInfo (the pin) instead. Both versions are read by
  river-pilot-mobile-ffi's reader, the one the iPhone app uses, so a link reads
  the same on both phones. The app scans the QR code itself with an embedded
  ZXing scanner (reading frames on the phone, keeping none, and stopping the
  camera while pasting a link), or the user pastes the link.
- **A link another app opens** (`river-pilot://pair` intent filter, from a browser
  or another scanner) pairs only after the user confirms a dialog naming the
  River Pilot and its address or the start of its endpoint id. Without that check,
  a web page could re-pair the phone with someone else's River Pilot.
- **The endpoint, pinned.** Iroh's QUIC handshake (TLS 1.3) authenticates
  both endpoint keys, and the library accepts only the endpoint id the phone
  paired with. The relays, lookup and direct addresses it dials come only
  from the daemon's authenticated welcome and later from the same session;
  the link's are hints for the first dial.
- **TLS, pinned, on the older path.** `PinnedCertificateTrust` trusts exactly
  the leaf key whose SPKI hashes to the pin, whatever names and dates the
  self-signed certificate carries. Its hostname check is the same key check.
  Nothing else is trusted, and there is no fallback. Cleartext traffic stays
  off (`android:usesCleartextTraffic="false"`).
- **Device key.** A P-256 key in the Android Keystore. Its private half
  can't be exported and the app never holds it. It is in StrongBox where the
  phone has it, else wherever the phone's Keystore keeps keys: secure
  hardware (the TEE) on most phones, which the app does not check. Over Iroh
  it signs, in each hello, a message the library builds from 32 bytes of that
  connection's TLS exporter, so a hello is good on that connection only. The
  library asks for the signature once per hello, on a blocking thread
  (`DeviceKeySigner`), never after the dial was cancelled. On the older path
  it signs `"river-pilot-direct-v1" ‖ 0 ‖ nonce ‖ pin` for each socket. Either way
  it carries the code the first time.
- **Transport key.** Iroh also needs an Ed25519 key, which the Keystore
  cannot hold. Each pairing has one: 32 random bytes from the library,
  sealed by AES-GCM under a non-exportable Keystore key of that pairing's own
  (StrongBox where present, no user authentication), bound to the device key
  it serves, and kept in no-backup storage (`noBackupFilesDir/river-pilot-transport`).
  The app opens it only to start that pairing's endpoint and clears its copy
  at once. It only lets the daemon tell its paired phones from strangers
  before the hello; on its own it opens nothing. A file that is missing,
  damaged, or sealed for another device key gives way to a new transport
  key, and the daemon admits the phone by its device key as before.
- **Allow on the computer.** Over Iroh a code is not enough on its own. The
  computer asks to allow the phone, showing six digits, and the phone shows
  "Confirm on Ada's Mac. It should show 418 207". Both ends compute the
  digits from the connection's TLS exporter, so they match only for the phone
  on that connection. The phone waits with no deadline of its own; a drop
  meanwhile (a lock, a network change, the process stopped) keeps the
  attempt on the computer, and the next dial with the same code and key
  reattaches and shows new digits. Only **Cancel**, or pairing elsewhere,
  ends the attempt there and closes the code; coming back to the app keeps
  the dial waiting. Deny ends the attempt ("Refused on Ada's Mac"), and a code two
  phones present is treated as leaked: both are refused and the code closes.
  The hello names the phone's model, Android version and app version
  (`Build`, `BuildConfig`) for the computer's list of phones.
- **The move to Iroh.** A pairing made before Iroh keeps connecting over
  pinned `wss://`. When that welcome offers the River Pilot's Iroh endpoint (`iroh`,
  inside the pinned TLS and after the device key's hello, so no one on the
  path can offer another), the app dials it beside `wss://`, with the same
  device key. Once Iroh welcomes the phone as the same River Pilot and device, the
  app swaps to it as soon as no call is in flight, failing and replaying
  nothing; a call made while it swaps waits for Iroh rather than being
  turned away. It saves the pairing with the Iroh endpoint. It keeps the `wss://`
  address and pin, which Iroh's welcome keeps current, for a computer rolled
  back to before Iroh. A dial that does not get through is tried again only
  at the next network change or launch.
- **Never weaker than today.** A moved pairing dials Iroh first. It uses the
  pinned `wss://` path, with the device key's hello, only when Iroh cannot
  reach the River Pilot; a refusal over Iroh (4001, 4004) stands. A `wss://`
  welcome with no `iroh` (a computer rolled back) makes the pairing
  `wss://`-first again until the River Pilot offers Iroh again. Finding that out
  takes one Iroh dial that gets no answer, which ends at QUIC's idle timeout
  (about 30 seconds, with no deadline of the app's own): the phone shows
  Connecting that long, once per rollback.
- **A fallback for pairings made over Iroh.** A computer that listens on
  addresses the user chose names, in Iroh's welcome, the `wss://` address and
  pin a build of it from before Iroh would serve after a rollback
  (`fallback`), which this build does not serve. The app keeps it with the
  pairing, replaced by each welcome that names one and kept by one that names
  none, and checks it as any `wss://` address: a `wss://` URL and a 32-byte
  pin. It dials it only when Iroh cannot reach the River Pilot and there is no
  `wss://` path the River Pilot serves now, on its usual backoff, never while Iroh
  works; a refusal over Iroh stands, as above. The fallback never comes
  first: reached there, a build from before Iroh leaves the pairing
  Iroh-first, as a build updated again serves no such path. So the phone
  dials Iroh first on each reconnect while the computer is rolled back, each
  time waiting out the one Iroh dial (about 30 seconds), and is back on Iroh
  by itself once it is updated again.
- **Pairing in progress.** The River Pilot paired before stays until the new one
  welcomes the phone. A refused code goes back to it (`DirectLink`). An
  attempt that gets no answer may still have spent the code, its welcome lost
  on the way, so the next attempt's code is refused with 4002. Only then,
  after an earlier attempt of the same pairing got no answer, does
  `DirectLink` try once more with the key alone. A 4002 on the first attempt
  is a refusal. A key-only attempt still needs a valid signature from a key
  the daemon holds as paired now: it never sends or reuses the code, and a
  revoked phone's key is refused with 4001, which leaves the code's refusal
  standing and pairs nothing.
- **Disconnecting.** Disconnect on the desktop closes the phone's connections, on
  both paths, with 4001. On that close, or a later hello refused with it,
  the app forgets the pairing, deletes its transport key and the Keystore
  key that sealed it, says so, and stops connecting. The device key stays,
  for a later pairing. No key changes on the computer.
- **Forget a computer.** Forgetting one paired computer marks that pairing
  `removing` in the app's private preferences, removes it (and its cached
  sidebar/conversations) at once without disturbing other paired computers, and
  tells it on a connection of its own: a key-only dial, then `unpair`. A
  River Pilot that cannot be reached is told on the next launch, return to the
  front, or network change, one try per event, with no timer. Only once it has
  heard, or refuses the phone as already removed (4001), does the mark go, with
  that pairing's transport key. A moved pairing's removal goes over Iroh, and
  over `wss://` when Iroh cannot reach the River Pilot; it never moves. So the
  computer's list of phones never keeps a phone that forgot it.
  Pairing that River Pilot again (the same id, endpoint id or certificate pin)
  drops the mark unsent and cancels a try under way, and the new pairing
  dials only once that try has ended and closed its connection: both are
  signed by the same device key, so a late `unpair` would remove the new
  pairing. A mark for another River Pilot keeps trying with its own transport key.
- **Background endpoint suspension.** After 15 seconds in the background
  (unless a pairing confirmation is awaiting Allow), the app pauses settled
  connections and releases their Iroh endpoints so multiple paired computers do
  not keep retrying against Android's `APP_BACKGROUND` network firewall. Coming
  back to the foreground resumes every paired computer at once.
- **Phones turned off** on the desktop (4004): the app stops retrying until
  it comes back to the front. **A River Pilot restarting** (4006): it redials at
  once.

## The native library

`river-pilot-mobile-ffi` is Rust, built with cargo-ndk for arm64-v8a, armeabi-v7a
and x86_64 (16 KB pages on the 64-bit ones), and reached through UniFFI's
Kotlin binding over JNA. Its DNS resolver reads the phone's DNS servers
through JNI, with the application `Context` the app hands it once, in
`Application.onCreate` (`MobileCore.installAndroidContext`); the library
keeps that one global reference. A panic in the library unwinds and is
caught at its boundary. No reason it returns carries a key, a code, an
exporter value or a signature, and the app logs none of them. A network
change (`ConnectivityManager`) reaches every running endpoint at once.

A frame from the computer larger than a quarter of the phone's memory ends
that connection (unreachable), and the phone connects again as after any
drop. That cap is new on Android (OkHttp set none) and comes with the
library. Confirmed by the maintainer, Nov 30, 2026.

## The threats

The verdicts are the iPhone app's:

- **An unpaired device** that reaches the daemon gets a challenge and a
  refusal. It gets no calls, events or threads.
- **A stolen QR code or link** pairs nothing over Iroh without the
  computer's Allow, for an attempt showing matching digits; on the older
  path, at most one phone, once, within 10 minutes. The app never logs or
  stores a code (the kit's `PairingLink.toString` and `PairingClaim.toString`
  leave it out; the library's own link and claim records, whose generated
  `toString` prints it, are only read into the kit's or handed to the dial)
  and holds it in memory until the welcome.
- **Replay.** A signature covers one connection's TLS exporter (Iroh) or one
  nonce and the pin of the certificate the phone saw (`wss://`), so a
  recorded hello fails on any other connection.
- **A relay, a lookup server or someone on the path** meets TLS 1.3 to keys
  they don't hold. They can delay or drop traffic and learn addresses and
  endpoint ids, but not read or change it.
- **A removed phone** is cut off at once and refused afterwards, on both
  paths.
- **A stolen transport key** (a rooted phone, a forensic copy) gets at most a
  few unwelcomed slots and no access: every connection also needs a
  signature from that phone's Keystore key.
- **A stolen, unlocked phone** is still the user. Disconnect it in the desktop's
  Settings → Phones.

## What the app stores

- **The device key:** in the Android Keystore, as above. It is the phone's,
  not a pairing's: forgetting a River Pilot keeps it.
- **The transport keys:** one per pairing, sealed as above, for the life of
  that pairing, removal included.
- **The pairings:** a JSON array (`pairings`, migrated automatically from the
  legacy single `pairing` key) of each paired daemon's endpoint id with the
  relays, lookup and direct addresses of its latest welcome; on the older path,
  the address and the pin; and the daemon's id and name, in the app's private
  preferences (`river-pilot-direct`), beside any pairings still marked
  `removing`. None of it is secret, and none of it works without the keys.
- **Saved conversations and unsent messages,** as on iPhone: bounded previews
  of recent conversations and each desktop's sidebar, so a launch shows them
  before it connects, and the full text of each message not yet delivered to a
  desktop that lists `commands`, so it goes out once the connection returns.
  They are in the app's private no-backup storage (`noBackupFilesDir`,
  `river-pilot-mobile`). Settings → Advanced shows their size, and **Clear cache**
  deletes the saved conversations and keeps the unsent messages.
- **Queued thread starts** include the prompt, destination, options, attachment
  references and request IDs in private no-backup storage. They and explicit
  after-turn messages use files older builds do not replay. A hub’s copy of an
  away computer’s threads is for reading only, never a delivery receipt. Replica
  previews omit the required live payload so older readers skip them on rollback.
- **Optional thread notifications** keep thread IDs, attention and completion
  marks, the last observed reply ID and sequence, and random one-use navigation
  tickets in private preferences. The notification contains no host, title or
  message. Tapping it cannot approve an action. The app checks the pairing and
  a live thread list before opening the thread. Turning notifications off clears
  the tickets and cancels the scheduled read-only checks. Forgetting a computer
  clears its notifications.
- **No pairing code** and no River Pilot secret. The app is excluded from backups
  (`android:allowBackup="false"`, `data_extraction_rules`), so neither the
  pairing nor anything else reaches another phone.

## Usage reporting

Only a configured signed release reports [usage](../../docs/privacy.md#mobile-usage-events).
This flow is independent of pairing. An isolated OkHttp client sends typed
counts, flags and fixed names over HTTPS to `api.mixpanel.com` (US), never
Pilot credentials or content. No SDK, cookie jar, redirects, device lookup,
request logging or shared connection pool. The server sees the source IP
even with geolocation disabled. The public project token is not a secret
or proof that an event came from this app.

The random UUID in `noBackupFilesDir/usage-install` links sessions until
app data is cleared or the app is uninstalled. Only that ID persists;
the event queue dies with the process. Previously transmitted events remain
subject to project retention. Blocking the endpoint does not disable Pilot.

## In-app updates

Signed direct-download release builds check `https://api.github.com/repos/riverai-org/river-pilot/releases/tags/river-pilot-android/latest`
over HTTPS (using `If-None-Match` ETags and an hourly foreground schedule,
toggleable in **Settings → About River Pilot → Updates**) and download
`SHA256SUMS` and `river-pilot-android.apk`
directly from GitHub Releases. Every initial URL and every HTTP redirect hop
(bounded to five hops, with API headers stripped on redirects) is validated to
use HTTPS on the default port with no userinfo and a host in `github.com`,
`api.github.com`, `objects.githubusercontent.com`,
`release-assets.githubusercontent.com`, or
`github-releases.githubusercontent.com`. Downloads go into app-private cache
(`cacheDir/river-pilot-updates`) with a 256 MiB cap and constant-time streaming
SHA-256 integrity verification against `SHA256SUMS`. Authenticity comes from
the signing key: before starting Android's `PackageInstaller`
(`REQUEST_INSTALL_PACKAGES`), the app verifies via `PackageManager` that the
APK's package name matches `ai.river.pilot`, its `versionCode` matches the
release metadata and strictly exceeds the installed build, and its signing
certificate (including APK Signature Scheme v3 rotation lineage) matches the
currently installed build; Android enforces the same-signer and monotonic
version rules again at install time. Any mismatch deletes the cached APK and
aborts. The installer streams bytes directly into a `PackageInstaller.Session`
without exposing a file URI and delivers commit results to an unexported
`UpdateInstallReceiver` checked against a persisted per-session random nonce.
Debug and `dev` checkout builds disable in-app updates.

Google Play builds do not create an APK update client or request package-install
permission. Their explicit **Open Google Play** action opens the app's HTTPS
listing in the Play Store, falling back to a browser. Google Play owns update
eligibility, delivery and installation for that distribution.

## Libraries

The release build carries no Google Play services and no Firebase: the
scanner is `com.journeyapps:zxing-android-embedded` over `com.google.zxing:core`,
both Apache-2.0, and JNA (`net.java.dev.jna:jna`), offered under the LGPL 2.1
or later or the Apache License 2.0, is taken under Apache-2.0. The release
notices list the Rust crates the native library links. No push notifications
are sent or received.
