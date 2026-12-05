---
name: interactive-page
description: Build self-contained interactive HTML pages that send user choices back to this River Pilot thread via parent.postMessage.
---

# Interactive HTML Pages

Use this skill when building an interactive HTML file (such as a multi-question
decision form, architecture picker, review checklist, or parameter tuner) that
opens in River Pilot's workspace preview and sends the user's choice back into this
thread.

## Page rules

- **Single self-contained HTML file**: inline all CSS and JavaScript, use inline
  SVG or `data:` URLs (or workspace-relative `<img>` files), and make zero
  external network requests (no CDNs, fonts, or `fetch` calls — the preview CSP
  blocks network access).
- **Respect River Pilot's sandbox**: the page runs in an opaque origin
  (`sandbox="allow-scripts"`). Do not rely on `localStorage`, `sessionStorage`,
  cookies, `alert()`/`confirm()`/`prompt()`, `<form action>`, or `window.open`.
- **Open the page**: write the `.html` file in the workspace and call
  `ui { action: "open_document", document: "<path>" }`.

## Sending a reply to the thread

Call `parent.postMessage` **only inside a real click or key handler**, once per
click (never on page load or inside timers). River Pilot takes one message per
trusted click or key press it saw inside the preview, within 1.5 seconds, while
the preview has the keyboard; anything else is ignored:

```html
<button data-answer="cache">Use the cache</button>
<button data-answer="fresh">Compute fresh</button>
<p id="status"></p>
<script>
  for (const button of document.querySelectorAll('button[data-answer]')) {
    button.addEventListener('click', () => {
      parent.postMessage(
        {
          type: 'river-pilot.reply',
          text: button.textContent.trim(),
          data: { question: 'caching', choice: button.dataset.answer },
        },
        '*',
      );
      document.getElementById('status').textContent = 'Sending…';
    });
  }

  window.addEventListener('message', (event) => {
    if (event.source !== window.parent) return;
    if (event.data && event.data.type === 'river-pilot.ack') {
      document.getElementById('status').textContent =
        {
          sent: 'Sent to the thread.',
          dismissed: 'Not sent.',
          limited: 'Too many replies just now; try again in a moment.',
          failed: 'River Pilot could not send it; it will offer to retry.',
        }[event.data.status] ?? '';
    }
  });
</script>
```

## Protocol & bounds

- **`river-pilot.reply`**: `{ type: "river-pilot.reply", text: string, data?: JsonValue }`
  - Only the own keys `type`, `text`, and optional `data` are accepted.
  - `text`: concise, human-readable summary (`1–2,000` chars, `<= 6,000` UTF-8
    bytes). The first time, River Pilot asks the user whether this page may
    interact with chat (**Always** or **Never**), without showing the text;
    after **Always**, each reply goes to the thread on its click. Write every
    reply so it stands on its own in the thread, as the user's choice.
  - `data`: optional JSON-serializable payload (`<= 8 KiB`, nesting depth
    `<= 8`). Batch multi-question forms behind one **Submit** button with an
    `answers` map in `data`.
- **`river-pilot.ack`** (host → page): `{ type: "river-pilot.ack", status: "sent" | "dismissed" | "limited" | "failed" }`
  posted back once the reply is saved to River Pilot's outbox (`sent`), when the user
  chose **Never** or the reply was dropped before it went (`dismissed`, also
  for every reply after Never), past the rate limit of 5 a minute (`limited`),
  or when River Pilot could not save it (`failed`; River Pilot offers the user a retry).
- **`river-pilot.open`** (optional): `{ type: "river-pilot.open", url: string }` opens an
  allowlisted URL (`https:`, `http:`, `mailto:`, `thread:`, or workspace path)
  on click.
