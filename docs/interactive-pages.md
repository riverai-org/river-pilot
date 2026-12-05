# Interactive HTML Previews

River Pilot previews `.html` files directly in an isolated, opaque-origin frame
(`river-pilot-page:` with `sandbox="allow-scripts"`), so client-side JavaScript works
out of the box for both workspace files and agent-generated HTML pages without
sharing River Pilot's origin, storage, network, or IPC.

## Security Boundaries

- **Opaque origin**: previews run with `sandbox="allow-scripts"` (never
  `allow-same-origin`), so `self.origin === "null"`. Page scripts cannot access
  `parent.document`, `parent.__TAURI_INTERNALS__`, `localStorage`, cookies,
  popups, modals, forms, or top-frame navigation.
- **No external network**: `river-pilot-page:` serves unmodified HTML bytes with a
  strict `Content-Security-Policy` header (`default-src 'none'`; inline scripts
  and styles allowed; `img-src` limited to the preview's own session plus
  `data:` and `blob:`). Relative workspace images render visually while keeping
  `<canvas>` tainted and `fetch()` blocked.
- **Zero HTML rewriting**: River Pilot serves the file bytes as written. Trusted
  `<a href>` clicks and `⌘E` / `Ctrl+E` quote selection are observed from an
  isolated WebKit script world (`river-pilot-preview-world`) invisible to page scripts.
- **Visible lifetime**: switching to another tab or hiding the workspace pane
  unmounts the preview iframe and closes its `river-pilot-page:` session.
- **Build-specific preview scheme**: open-source builds serve previews on
  `river-pilot-page:` (`river-pilot-page://<session>/...` on macOS and Linux, or
  `http://river-pilot-page.<session>.localhost/...` on Windows WebView2).
  Distribution flavors that register a distinct `AppFlavor::page_scheme`
  (conventionally `<url_scheme>-page:`) use that build's scheme instead so
  side-by-side builds stay isolated. Preview rendering works on Windows, while
  the isolated script-world bridge (trusted link clicks, quote selection, and
  page-to-thread replies) currently requires macOS or Linux.

## Page-to-Thread Replies (Opt-In)

Page-to-thread replies and the optional `interactive-page` skill are **off by
default** so they add zero prompt overhead until enabled.

Turn them on in **Settings → Agent → HTML previews** (`pageReplies = true` in
`config.toml`; keys use camelCase and unknown keys fail parsing):

1. Agents receive the optional built-in `interactive-page` skill on each
   thread's next turn.
2. Interactive HTML previews can post structured replies to the open thread from
   inside a real click/submit handler:

```html
<button id="choose">Use SQLite</button>
<script>
  document.getElementById('choose').addEventListener('click', () => {
    parent.postMessage(
      {
        type: 'river-pilot.reply',
        text: 'Use SQLite',
        data: { storage: 'sqlite' },
      },
      '*',
    );
  });

  window.addEventListener('message', (event) => {
    if (event.source !== window.parent) return;
    if (event.data?.type === 'river-pilot.ack') {
      console.log('River Pilot reply status:', event.data.status); // 'sent' | 'dismissed' | 'limited' | 'failed'
    }
  });
</script>
```

`pageReplies` is configured per host. Toggling **Let HTML previews reply to
threads** in desktop Settings writes `pageReplies` only to the desktop host's
own `config.toml` (the daemon the window attaches to): turning it on enables
preview replies in the window (on macOS and Linux) and lists the
`interactive-page` skill for threads running on that host. For agents on a
linked remote host to receive the `interactive-page` skill, add
`pageReplies = true` to that host's own `config.toml`
([Where settings live](settings.md#where-settings-live)); its daemon reloads
`config.toml` when it changes and includes the skill on each thread's next turn.

### Gates & Attribution

- **One message per gesture, with the keyboard in the frame**: River Pilot accepts a
  `river-pilot.reply` or `river-pilot.open` only from the preview iframe it shows, only
  while the frame has the keyboard, and only when paired with an unused trusted
  click or key press that River Pilot's isolated script world saw in that frame and
  timed (within 1.5 seconds after the gesture, with 5 ms of clock skew). Each
  gesture authorizes at most one message; a second message from the same click, a
  load-time post, or any other message without an eligible unused gesture is
  ignored (because pairing is time-based, a timer firing within 1.5 seconds of an
  unused gesture can still consume it). Moving the keyboard out of the frame, or
  turning replies off, voids whatever was pending.
- **Schema & rate limits**: `text` must be 1–2,000 characters (`<= 6,000` UTF-8
  bytes); optional `data` must be JSON `<= 8 KiB` with depth `<= 8`; at most 5
  sent replies per minute per document; past that, a notice above the preview
  says so until the minute frees a place.
- **Asking once: Always or Never**: an HTML preview shows nothing about
  replies until its page first tries to send one. Then River Pilot holds that reply
  and shows a stripe above the preview asking **Allow this page to interact
  with chat?**, with an (i) that explains the details and two answers:
  - **Always** sends the held reply, and each later reply goes on its own
    click or key press in the page, within the rate limit.
  - **Never** dismisses the held reply and ignores the file's replies after
    that, without asking again.

  Once answered, a speech-bubble icon at the right of the document's action row
  shows the answer: in the accent colour while replies are allowed, struck
  through while they are blocked, each with a tooltip saying so. Clicking it
  switches between the two and persists the change immediately.

  River Pilot never shows the reply's text before sending it, so the model is told
  the user did not review it. The answer is persisted in this app's local
  storage per `(thread, host, file path)` (bounded to the 500 most recently used
  entries): it stays in effect across thread switches, file edits on disk, and
  River Pilot restarts until you change it with the replies icon (or delete the
  thread or clear local history). Different threads and different hosts with the
  same path ask separately. Turning **Let HTML previews reply to threads** off
  in Settings immediately stops all page replies, hides the banner and icon, and
  drops any pending or held replies while keeping saved per-file choices dormant
  until you turn the setting back on.
- **What the page hears**: `river-pilot.ack` with `status` `sent` once the reply is
  saved to River Pilot's outbox; `dismissed` after **Never**, a dismissed failure, or
  a switch to blocked, turning replies off, or switching threads while a
  question is unanswered dropping a reply held for the answer or kept for Retry; `limited` past the rate limit (a
  notice above the preview says so until a place frees); and `failed` when
  River Pilot could not save it. A failed reply is kept while the page stays
  allowed: a notice above the preview offers **Retry**. At most 8 of a page's
  replies are held for the answer, failed, or being sent at once; past that,
  its next reply is refused and the notice says so.
- **Hosts that predate page replies**: a reply is sent typed only when both
  this computer's daemon and the thread's host take page replies; otherwise
  River Pilot says the host cannot take them, and every link between them refuses a
  typed reply rather than dropping its attribution.
- **Prompt & transcript attribution**: Sent replies appear in the transcript
  with a **From `<file>`** chip that opens the file on the machine it came from
  (older clients display `"From <file>: <text>"`), are framed to the model as
  page-produced output rather than direct typed instructions, do not expand
  `@thread` mentions, and are excluded from automatic user memory capture. The
  content hash is the SHA-256 of the exact live bytes the preview currently
  serves.

## Known Residual Risks

- A busy loop (`while (true) {}`) inside a visible preview shares the main
  window's WebContent thread until the tab is switched or closed.
- On Linux WebKitGTK, `navigator.clipboard.writeText(...)` inside a real click
  handler can overwrite the system clipboard despite `Permissions-Policy`.
