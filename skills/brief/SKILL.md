---
name: brief
description: Write or revise a brief, a document the user keeps and rereads in the Briefs pane. Use when the user asks for a brief, write-up, report, or summary to keep, such as "write up a brief on the state of our research into X", or when producing a recurring report such as an hourly or daily brief.
---

# Brief

A brief records what is known so the user can come back to it later. Unlike a
plan, it needs no approval and starts no work.

1. Gather the facts first: read the code, threads, PRs, and records the brief
   covers. Cite each claim's source as a link: a file, a PR, a thread
   (`thread:<id>`), a plan (`plan:<id>`), or another brief (`brief:<id>`).
2. Save it with `create_brief`. Give it a title the user can find it by and a
   one-sentence summary. Lead the body with the answer, then the evidence,
   then open questions.
3. Link it in your reply as `[Title](brief:<id>)` instead of repeating it.

Each report of a recurring series is its own brief, with the date or time in
its title, so earlier reports stay readable. When the user asks to correct or
extend an existing brief, read it with `read_brief` and revise it with
`update_brief`; do not write a copy. `read_brief` without an id lists every
brief, so check for one on the same subject before writing a new one.

## Rich HTML briefs (when enabled)

When **Rich HTML briefs** is enabled in Settings, write `text` as a complete,
self-contained HTML document instead of Markdown:

- Start with `<!DOCTYPE html>` and `<html lang="en">` with inline `<style>`
  in `<head>`.
- Structure content for fast visual scanning: headline + executive summary,
  KPI summary cards, inline `<svg>` diagrams where architecture, topology, or
  flow is clearer visually, structured tables, and `<details>`/`<summary>`
  sections for deep evidence.
- Support both light and dark modes using `:root` and `:root[data-theme="dark"]`
  custom properties (`--bg`, `--sheet`, `--surface`, `--surface-subtle`,
  `--ink`, `--ink-2`, `--muted`, `--border`, `--border-strong`, `--green`).
  River Pilot sets `data-theme` on `<html>` automatically; do not add a theme
  toggle or theme script.
- Keep pages readable under Print / Save PDF (`@media print`).
- Include **no external scripts, stylesheets, web fonts, or remote image URLs**,
  and do not rely on inline `<script>` or workspace image file paths for core
  brief content (network access and local image loads are blocked in brief
  rendering; use inline `<svg>` or `data:` URIs for visuals, and keep the
  underlying HTML readable without JavaScript so Print / Save PDF, older
  scriptless renderers, and the Markdown fallback remain complete).
- For optional client-side interactivity (such as inline decision cards, tabs,
  or table sorting), prefer the declarative `<section data-rp-questions>` markup
  below (no custom JavaScript required) or keep any inline `<script>` strictly
  progressive inside River Pilot's opaque-origin, zero-network sandbox
  (`sandbox="allow-scripts"`, no `sessionStorage`, cookies, `<form action>`, or
  network access). Plain `window.localStorage` persists per brief across
  revisions, theme switches, tab switches, and restarts (up to 64 KiB per brief).
- Use standard `<a href="...">` links for internal `#section` anchors,
  `thread:<id>`, `plan:<id>`, `brief:<id>`, workspace file paths, and `https://`
  URLs.
- `create_brief` and `update_brief` automatically store the full HTML in `html`
  and derive a Markdown fallback in `text` for older readers and exports. When
  revising an HTML brief, inspect its `html` field from `read_brief` and pass
  the updated HTML in `text`.

### Interactive state and inline decision cards

- **Persistent view state (`window.localStorage`)**: Preserve client-side UI
  state (active tabs, table filters/sort columns, checked items, open
  `<details>`) across brief revisions, theme switches, tab switches, and
  restarts using standard `window.localStorage` (up to `64 KiB` JSON per
  persisted brief; hydrates synchronously before `<head>` scripts run and saves
  automatically). Inline decision cards store their state under the
  `rp-questions` key; briefs with custom UI state can use `localStorage`
  directly or `window.RiverPilotBrief.getState()`, `setState(patch)`, and
  `onStateRestore(fn)` (stored under `rp-brief-state`).
- **Inline decision cards (matching River Pilot's question cards)**: When a
  brief asks the user for a decision or input and the `interactive-page` skill
  is available (page replies are enabled), embed the decision card **inside the
  HTML brief itself** so option clicks and typing only update local selection
  state and `localStorage`, and replies are sent exclusively when the user
  clicks **Send**, **Ignore**, or **Explain**.
  - **Declarative form (recommended — zero custom JS required):** Place one or
    more `<section data-rp-questions>` containers anywhere in the brief with a
    `<script type="application/json">` payload (use a distinct `id` for each
    new decision across revisions) and readable static fallback HTML alongside
    it so older scriptless HTML renderers and daemons still display the
    questions and options (the interactive card replaces the fallback on load):
    ```html
    <section data-rp-questions>
      <p><strong>Which approach should we take?</strong></p>
      <ul><li>Option A (Recommended)</li><li>Option B</li></ul>
      <p><strong>Which checks must run first?</strong></p>
      <ul><li>Check 1</li><li>Check 2</li><li>Check 3</li></ul>
      <script type="application/json">
      {
        "id": "decision-1",
        "questions": [
          {
            "id": "choice",
            "question": "Which approach should we take?",
            "options": ["Option A", "Option B"],
            "recommendation": "Option A"
          },
          {
            "id": "checks",
            "question": "Which checks must run first?",
            "multiple": true,
            "options": ["Check 1", "Check 2", "Check 3"]
          }
        ]
      }
      </script>
    </section>
    ```
    River Pilot automatically renders it with native question-card styling
    (single-select radios, multi-select checkboxes, `Recommended` label, `A`/`B`
    shortcut keys, per-question `Skip this question` when multiple questions are
    present, an **Additional note** textarea, and **Send / Ignore / Explain**
    action buttons), persists drafts and **Answered / Skipped / Asked** state in
    `localStorage`, extracts readable questions and options into the persisted
    Markdown fallback for non-HTML readers, and routes actions to the brief's
    owning thread.
  - **Programmatic helper:** `window.RiverPilotBrief` is injected before author
    scripts, so briefs with custom interactive views can call
    `window.RiverPilotBrief.mountQuestions(el, spec)` (returning
    `{ setSelected, setNote, getValues }`) and read/write custom brief state via
    `localStorage` or `getState()`, `setState(patch)`, and `onStateRestore(fn)`.
  - **Direct bridge messages:** Clicking **Send**, **Ignore**, or **Explain**
    inside a brief sends gesture-gated messages to `window.parent` after the
    user confirms allowing replies for that brief (remembered per brief across
    revisions and changeable via the replies icon in the brief header):
    - **Send:** `{ type: 'river-pilot.reply', action: 'send', text, data?, nonce? }`
      (`text <= 2,000` chars / `6,000` UTF-8 bytes; JSON `data <= 8 KiB`, depth
      `<= 8`; `nonce <= 64` chars).
    - **Ignore:** `{ type: 'river-pilot.reply', action: 'ignore', text, data?, nonce? }`.
    - **Explain:** `{ type: 'river-pilot.explain', questions: string[], text?, nonce? }`
      (`<= 24` questions of `<= 500` chars each).
    - Host responds with `{ type: 'river-pilot.ack', status, nonce? }`
      (`'sent' | 'limited' | 'failed' | 'dismissed'`). All three actions arrive
      in the owning thread as typed page replies framed as page-produced input.
