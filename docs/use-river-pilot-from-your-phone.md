# Use River Pilot from your phone

The River Pilot app for iPhone and Android shows every thread on your computer.
From it you can start a thread, send messages, steer a thread while it
works, stop a turn, answer questions and approve actions. The phone connects
to River Pilot on your computer, end to end encrypted, directly or through a relay
that can't read it. You don't need a River Pilot account.

## 0. Install the app

- **Android:** on the phone, download
  [`river-pilot-android.apk`](https://github.com/riverai-org/river-pilot/releases/download/river-pilot-android/latest/river-pilot-android.apk),
  open it, and allow your browser to install apps when Android asks. The app
  then checks for new releases and offers each one as an update
  (**Settings → Updates**).
- **iPhone:** releases go out through TestFlight. To build and install it
  yourself with Xcode, see [apps/ios/README.md](../apps/ios/README.md).

Phone builds from before direct connections reached River Pilot through a hosted
relay, which is gone; update the app and pair it. To build either app
yourself, see
[apps/ios/README.md](../apps/ios/README.md) and
[apps/android/README.md](../apps/android/README.md).

## 1. Choose how the phone connects (optional)

There is nothing to turn on: pairing a phone lets phones connect. Until you pair
one, and again once none is paired, River Pilot contacts nothing for phones.

In **Settings → Phones** you can first choose how the phone reaches the computer:

- **Public relays (n0.computer)**, the default. The phone reaches the
  computer from anywhere: directly when it can, and otherwise through one of
  n0.computer's public relays. While phones are allowed, the computer stays
  connected to its relay, and a phone's connection may start or stay there.
  A relay passes encrypted traffic and sees the two devices' addresses and
  the timing of their traffic, never what they say.
- **Your own relay…**: an `iroh-relay` you run. The phone uses it without
  any setup of its own.
- **None**: the phone reaches the computer only directly, on the same Wi-Fi,
  over Tailscale, or another VPN you run.

The status line under the choices then reads "Ready: phones can reach this
computer from anywhere" (with a relay) or "Ready: direct only" (with none).
Otherwise it says why not: the UDP port is in use by another program (choose
another under **Advanced**; River Pilot never changes it by itself), the computer
has no network address phones can reach, or it can't reach the relay yet,
with the reason, while phones on the same network or a VPN can already
connect. On a network that blocks UDP it says so: phones then connect
through the relay only.

**Advanced** holds the rest:

- **Lookup**: how a phone finds which relay the computer is on. Automatic
  uses n0.computer's DNS with public relays, and none otherwise; you can
  also choose none, or your own `iroh-dns-server`. It never publishes the
  computer's IP addresses.
- **Listen on**: every network interface, or only the addresses you tick,
  such as the computer's Tailscale address. Chosen addresses keep the UDP
  port off every other network, and off the router.
- **Router port mapping**: off by default on fresh installs and computers
  moved from the older connection alike. If you turn it on here (or
  `river-pilot-daemon phones enable --port-mapping on`) while listening on every
  network interface, River Pilot asks your router to forward one UDP port to this
  computer (UPnP, NAT-PMP, PCP), so more phones reach it directly. River Pilot
  asks for a lease of at most 2 hours (1 hour over PCP); a router may grant
  a longer one. Once phones or port mapping are off, River Pilot stops renewing
  the mapping and your router drops it when its lease ends.
- **UDP port**: picked the first time phones are allowed, then kept, so
  firewall rules keep working.
- This computer's connection id, which every pairing code carries, its
  public address as River Pilot's network check saw it, and **Reset connection
  key…** (see [Remove a phone](#remove-a-phone)).

On a computer without a screen, such as a cloud VM or a server running
`river-pilot-daemon`, do the same from a shell:

```sh
river-pilot-daemon phones enable                      # public relays
river-pilot-daemon phones enable --relays none --listen 100.101.102.103
```

The phone uses the models that computer is set up for. If it has none yet, run
this in a shell on it:

```sh
~/.local/share/river-pilot/daemon/current/river-pilot-daemon onboard doctor
```

It prints the command that signs the computer in to a hosted account: you open
a page on the phone, and paste the code it shows back into the shell
([Signing in with a code](providers.md#signing-in-with-a-code)). When a thread
stops because such a computer is signed out, the phone shows the same command.

## 2. Pair the phone

1. On the computer, click the phone icon and choose **Pair a phone**. River Pilot shows a QR code and a
   link, and "Works once, for 10 minutes". Headless, run `river-pilot-daemon
   pair`, which prints the QR code in the terminal.
2. On the phone:
   - **iPhone:** open River Pilot, tap **Connect your computer**, then **I see
     the code**, and point the phone at the QR code. Or tap **Paste a link
     instead**. The Camera app works too: it opens the code in River Pilot.
   - **Android:** open River Pilot and tap **Scan the pairing code**. Or paste the
     link.
3. The phone shows six digits and asks you to confirm on the computer. The
   computer hides the code and asks, with the digits large above it: "A
   phone that calls itself “Ada's iPhone” (iPhone 17 Pro) wants to connect.
   Allow it only if you just scanned this code, and it shows 418 207." The
   name is the one the phone gave, with any control characters removed.
   Check that the digits match, then choose **Allow**. **Deny**, or closing
   Settings, refuses the phone and closes the code. Headless, `river-pilot-daemon
   pair` asks `Allow? [y/N]`.
4. The computer says "Paired with Ada's iPhone", and the phone lists your
   threads.

If the phone drops while it waits, for example because it locked, it comes
back with the same code and new digits, and the prompt follows: the
computer says the digits changed, so check them again. An Allow clicked on
the prompt from before does nothing.

The computer says how a code that didn't pair ended:

- you denied it;
- "This code expired. Make a new code.": its 10 minutes passed. With a
  phone waiting, the prompt stays, and an Allow after the 10 minutes is
  refused as expired;
- "Two phones used this code. It may have been seen by someone else. Make a
  new code.";
- "Ada's iPhone cancelled": the phone's own Cancel.

A pairing link opened from another app, such as the Camera or a browser,
always asks first, so a link someone sends you can't connect your phone to
their computer without your say.

Treat the code like a password, though it can't pair a phone without your
Allow.

Traffic between the phone and the computer is encrypted end to end. The
phone trusts only the computer it paired with, so neither a relay nor anyone
on a shared Wi-Fi can read it or pretend to be your computer.

## Preview and save attachments on iPhone

Tap a picture in a conversation to open it. Pinch or double-tap to zoom,
drag to pan, and double-tap again to fit the picture to the screen.

Tap a file card to preview it. To keep the original, tap the download arrow,
choose **On My iPhone** or another location in Files, then tap **Save**.
You can save an attachment even if iOS can’t preview its format.

For documents, the computer must support attachment downloads. Older
computers can still show previews. A preview may contain only the first
lines of a file, so the app never saves it in place of the original.

## Phones paired before

A phone paired with an older River Pilot keeps working after the update, with
nothing to do and no need to pair again. Once both the computer and the
phone app are updated, the phone moves to the new connection by itself. The
update turns on n0.computer's public relays on a computer that allowed
phones, so its phones also work away from its network. Settings → Phones
says so once, until you choose **OK** or other relays: "Phones now connect
with Iroh, and can reach this computer from anywhere through n0.computer's
public relays. The relays see addresses and timing, never content." To turn
them off, choose **None: same network or VPN only** under Relays, or your
own relay. Until a phone's app is updated, the list shows it as "Older app
(wss://)", and Settings says where those phones still connect.

If the computer listened on a name that doesn't resolve yet, the move waits
for it. Settings then says "Moving phones to the new connection; phones on
the older app keep working", or, with phones off, that they move once you
turn them on and the name can be found. Until the move is done it offers
only that older switch and the list of phones, where Disconnect and
Rename still work. While the older connection can't listen (its name can't
be found, or its port is taken), you can choose where phones connect now,
every network interface or the addresses you tick, and **Move phones now**
moves them there, with router port mapping off; nothing moves without that
click.

## Paired phones

The phone icon shows a green dot while a phone is connected; click it to see
your phones and which are connected. Settings → Phones lists every paired
phone in full, most recently active first. Each shows:

- its name;
- **Type**: such as "iPhone 17 Pro · iOS 27.1 · River Pilot 1.4", or "Older River Pilot
  app" for an app that doesn't say;
- **Connection**: "Iroh, direct", "Iroh, relayed", or "Older app (wss://)";
- **IP**: the address the computer saw, and whether it is on Tailscale, the
  local network or the internet. Through a relay: "Relayed via" the relay,
  and beside it the public address the phone reports for itself, marked
  "reported by the phone": the phone's word, which River Pilot never checks;
- **Last active**: "Connected now", or when its last connection closed;
- **Paired**: the date.

**Rename** changes the name the computer shows. The list stays on this
computer: it is never sent to linked hosts or
anywhere else. Headless: `river-pilot-daemon phones`, and `river-pilot-daemon phones
rename <id> <name>`.

## Remove a phone

- **From the computer:** **Disconnect** beside the phone, then Disconnect again in
  the confirmation, disconnects it at once. Only that phone is removed: it
  can't connect again until it pairs with a new code and your Allow. No key
  changes, and every other phone stays connected. Headless: `river-pilot-daemon
  phones revoke <id>`.
- **From the phone:** Settings → **Forget this River Pilot**.
- **Every phone at once:** **Disconnect every phone…**. Each must pair again;
  the computer's connection key stays the same.
- **Reset connection key…** (under Advanced) gives the computer a new key and
  unpairs every phone. Use it only if this computer's own key file may have
  been copied, never for a lost phone: disconnect that phone instead. Phones not
  connected at the time see the computer as offline until they pair again.
  Settings offers it too when it hears that another computer is using this
  computer's connection key.

Once no phone is paired and no code is open, River Pilot stops listening for
phones and leaves its relay, however the last phone went and with no window
open. `river-pilot-daemon phones disable` disconnects every phone but keeps the
pairings; **Reconnect them**, under the phone icon or in Settings → Phones, lets
them back in.

## When the phone can't connect

- **Offline:** the phone can't reach the computer. The reason is under
  Connection in the app's Settings → Advanced. Check that the computer is
  awake and River Pilot running. With
  relays off, check that the phone is on a network that reaches the computer
  (is Tailscale on, on both?). The app keeps trying by itself.
- **"Phones were turned off on this River Pilot."**: choose **Reconnect them**
  under the computer's phone icon, then bring the app to the front.
- **"… removed this phone."**: the phone was disconnected on the computer, and the
  app has forgotten that pairing. Pair it again with a new code.
- **"… reset its connection key. Pair again."**: the computer's key was
  reset. Pair again with a new code.

## What the phone can do

A message sent from the phone runs exactly as one typed on the computer. The
phone can change a thread's model, reasoning effort and context window, and
reorder and rename warps. It cannot change settings, instructions, a thread's
place, or the computer's selection and drafts. `apps/android/README.md` lists
what the Android app does beyond the iPhone app.

Phones get no push notifications: what waits on you shows under Needs you in
the app's Threads while it is open.

How it works, and what each side checks: [docs/phones.md](phones.md).
