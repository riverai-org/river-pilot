---
name: brief
description: Write or revise a brief, a Markdown document the user keeps and rereads in the Briefs pane. Use when the user asks for a brief, write-up, report, or summary to keep, such as "write up a brief on the state of our research into X", or when producing a recurring report such as an hourly or daily brief.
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
