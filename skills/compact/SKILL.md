---
name: compact
description: Compact this thread's model context on demand. Use when the user invokes /compact, asks to compact the conversation, or the agent needs to free context before the automatic threshold.
---

# Compact

Call `compact` with `{}`. River Pilot compacts at the next safe model-call boundary.
Do not stop running tools or discard queued work.

The tool reports whether compaction was requested or there was nothing eligible
to compact. A request is not a completion report. Do not call it repeatedly to
check progress.

After compaction, continue the current task. If compaction was the whole request,
give a brief reply. Saved history stays intact, but the model's compacted context
is lossy; re-read files when exact details matter.
