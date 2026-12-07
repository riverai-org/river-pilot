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
  and do not rely on inline `<script>` or workspace image file paths (scripts
  and local image loads are blocked in brief rendering; use inline `<svg>` or
  `data:` URIs for visuals).
- Use standard `<a href="...">` links for internal `#section` anchors,
  `thread:<id>`, `plan:<id>`, `brief:<id>`, workspace file paths, and `https://`
  URLs.
- `create_brief` and `update_brief` automatically store the full HTML in `html`
  and derive a Markdown fallback in `text` for older readers and exports. When
  revising an HTML brief, inspect its `html` field from `read_brief` and pass
  the updated HTML in `text`.
