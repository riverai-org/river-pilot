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

## View State Persistence

Because previews run in an opaque origin, `localStorage` and `sessionStorage`
throw `SecurityError`, and every live file update mounts a fresh preview
session. Pages that want UI state (expanded `<details>` cards, scroll position,
active filters) to survive file rewrites on disk, tab or thread switches, and
River Pilot restarts can use the host-held page-state channel.

This channel requires **no `pageReplies` opt-in**, **no user gesture**, and
**no iframe focus**, because it holds strictly client-side view state that
never leaves the desktop window.

### Protocol

1. Optionally declare a stable identity in `<head>` with
   `<meta name="river-pilot-state-id" content="...">` (1–128 UTF-8 bytes, no
   control characters). When omitted, River Pilot falls back to the document's
   `<head><title>` (or empty if untitled).
2. On startup, register a `message` listener checking
   `event.source === window.parent`, then request saved state with
   `{ type: 'river-pilot.state.get' }`.
3. If saved state exists for this `(thread, host, canonical path)` and matching
   page identity, River Pilot replies once to that frame with
   `{ type: 'river-pilot.state.restore', state }`. If no saved state exists,
   River Pilot sends nothing so the page keeps its defaults.
4. Save updates with `parent.postMessage({ type: 'river-pilot.state', state }, '*')`.
   Send `state: null` (or omit `state`) to clear the stored state.

```html
<head>
  <meta name="river-pilot-state-id" content="my-report" />
  <title>My Report</title>
</head>
<script>
  (() => {
    let restoring = false;
    let scrollTimer = null;
    const snapshot = () => ({
      open: [...document.querySelectorAll('details[id]')].filter((d) => d.open).map((d) => d.id),
      scrollY: Math.round(window.scrollY),
    });
    const saveNow = () => {
      if (restoring) return;
      clearTimeout(scrollTimer);
      scrollTimer = null;
      parent.postMessage({ type: 'river-pilot.state', state: snapshot() }, '*');
    };

    window.addEventListener('message', (event) => {
      if (event.source !== window.parent) return;
      if (event.data?.type !== 'river-pilot.state.restore') return;
      const state = event.data.state;
      if (!state || typeof state !== 'object') return;
      restoring = true;
      if (Array.isArray(state.open)) {
        const open = new Set(state.open);
        for (const d of document.querySelectorAll('details[id]')) d.open = open.has(d.id);
      }
      if (typeof state.scrollY === 'number') window.scrollTo(0, state.scrollY);
      requestAnimationFrame(() => {
        restoring = false;
      });
    });

    document.addEventListener('toggle', saveNow, true);
    window.addEventListener(
      'scroll',
      () => {
        if (restoring || scrollTimer !== null) return;
        scrollTimer = setTimeout(saveNow, 150);
      },
      { passive: true },
    );

    parent.postMessage({ type: 'river-pilot.state.get' }, '*');
  })();
</script>
```

### Limits & Storage

- **Payload bounds**: strictly JSON-serializable values (`<= 64 KiB` serialized
  UTF-8 bytes, nesting depth `<= 16`, total object keys `<= 1,000`, total JSON
  values `<= 4,096`). Non-JSON values (`NaN`, `Infinity`, `undefined` fields,
  `Date`, `RegExp`, `Map`, `Set`, cycles) and prototype-pollution keys
  (`__proto__`, `constructor`, `prototype`) are rejected.
- **Rate limits & coalescing**: per preview session, up to `120` writes per
  second and `32` `river-pilot.state.get` requests per 10 seconds are accepted.
  Valid writes update the in-memory store immediately (so rapid file reloads
  restore the newest state synchronously) and coalesce `localStorage` writes on
  a 500 ms interval, flushing synchronously on `pagehide` and `beforeunload`.
- **Storage & eviction**: stored locally in the desktop window's `localStorage`
  under `river-pilot-page-state` (`version: 1`), bounded by an LRU cap of `100`
  entries and `1 MiB` total serialized state bytes. Under `QuotaExceededError`,
  oldest entries are progressively evicted to keep active entries durable;
  deletions fail closed by removing stale storage. Entries are pruned on thread
  deletion and cleared by **Delete all local history** and **Full reset**.

## Threat Model

The page-state channel is designed so an untrusted or rewritten HTML file can
store only its own bounded client-side view state without leaking across pages,
exhausting host resources, or escalating privileges.

1. **Isolation**: state is keyed strictly by `(threadId, host, canonicalPath)`
   where `canonicalPath` resolves symlinks on the file's host (ordinary document
   reads and watches re-resolve the current canonical target on each read, while
   confined reads and watches reject any ancestor or leaf drift from their
   supplied canonical path, using platform-specific checked opens: step-by-step
   anchored `openat(..., O_NOFOLLOW)` from `/` with `O_PATH` on Linux/FreeBSD,
   atomic `O_NOFOLLOW_ANY` on Apple platforms, and `open_regular_nofollow` +
   `GetFinalPathNameByHandleW` on Windows) and normalizes `..`, `.`, redundant
   slashes, and Windows path spellings. Persistence is gated on the actual
   file-serving daemon (local or linked peer) advertising the
   `canonical_document_paths` capability across both the document read and the
   live preview session, so older or rolled-back daemons never restore state
   against unverified paths. Retained dirty drafts stay bound to
   `buffer.base.path` rather than `buffer.disk.path` so an alias retarget cannot
   attach another file's state to a draft. Previews with no owning thread
   disable persistence entirely (no shared unthreaded bucket). One page can
   never read another file's state, or the same file's state in another thread
   or on another host.
2. **Same path, different page**: overwriting a path with a different document
   (for example, reusing a scratch path for an unrelated report) could
   otherwise leak or clobber the previous page's state. Rather than relying only
   on the file path (which leaks on path reuse) or only on `<title>` (which
   breaks dashboards that put live counts or timestamps in `<title>`),
   River Pilot derives a read-only `pageId` from `<head>` without modifying the
   HTML: explicit `<meta name="river-pilot-state-id" content="...">` takes
   precedence, falling back to `<head><title>`. When a non-empty page with a different
   `pageId` opens or requests state at the same path, the host refuses to
   restore the old state and evicts it. Empty/whitespace reads during
   non-atomic truncates do not evict state. *Accepted residual risk*: two
   unrelated untitled pages written sequentially to the exact same path both
   have `pageId === ""`; pages should declare `<title>` or
   `<meta name="river-pilot-state-id">` to isolate against path reuse.
3. **Who can talk**: the host accepts `river-pilot.state` and
   `river-pilot.state.get` only when `event.source === iframe.contentWindow`
   (the exact active, connected top-level preview iframe), `event.origin` is
   opaque (`"null"`), and the preview session is still active. Nested frames
   are both blocked by `frame-src 'none'` and rejected by the `event.source`
   check. Restores use request/response (`river-pilot.state.get` →
   `river-pilot.state.restore`) rather than unasked host pushes, so non-opt-in
   pages never receive unsolicited data and late/deferred scripts never miss a
   push. Replies are posted exclusively to `iframe.contentWindow`.
4. **Data handling**: untrusted payloads are validated by a bounded recursive
   walk before `JSON.stringify` (64 KiB serialized UTF-8 limit, depth `<= 16`,
   `<= 1,000` object keys, `<= 4,096` nodes, cycle detection, plain-object and
   finite-number checks, and rejection of `__proto__`, `constructor`, and
   `prototype` keys), with zero `eval` or HTML injection. Persisted entries
   loaded from `localStorage` pass through the same validator. Per-session
   rolling rate limits (120 writes/s, 32 reads/10s) prevent main-thread CPU
   floods, 500 ms coalesced writes prevent storage stalls, and the 100-entry /
   1 MiB LRU cap bounds disk usage. Entries are pruned on thread deletion and
   wiped by local history deletion / full reset.
5. **No escalation**: the page-state handler is completely separate from
   `pageReplies`, `GestureGate`, outbox submission, link opening, and Tauri IPC.
   State messages never reach the chat transcript, the agent, the outbox,
   page-reply grants, or any Tauri command; they carry no authority or gesture
   credit and cannot forge a reply or bypass the **Always** / **Never** stripe.
6. **Persistence, privacy, and why not `window.name`**: state is stored only in
   the desktop WebView's `localStorage` (`river-pilot-page-state`) and never
   synced to daemons, remote hosts, peers, or telemetry. A malicious page at
   one path cannot use it to track the user across files, threads, hosts, or
   replacement pages with different `pageId`s, and cannot exfiltrate stored
   bytes because CSP blocks all network traffic (`default-src 'none'`) and
   state never leaves the window. *Accepted residual risk*: within the same
   `(thread, host, canonicalPath, pageId)`, a page can persist up to 64 KiB of
   opaque JSON across its own edits — that is the feature's purpose, bounded
   and cleared on replacement, thread deletion, or history reset. Reusing a
   single `<iframe>` across loads so `window.name` survives was rejected: it
   provides weaker isolation (`window.name` can leak to a different file loaded
   into the same frame), is cleared on cross-origin navigations in modern
   WebKit under opaque origins, and does not survive tab/thread switches or
   restarts.

## Known Residual Risks

- A busy loop (`while (true) {}`) inside a visible preview shares the main
  window's WebContent thread until the tab is switched or closed.
- On Linux WebKitGTK, `navigator.clipboard.writeText(...)` inside a real click
  handler can overwrite the system clipboard despite `Permissions-Policy`.
