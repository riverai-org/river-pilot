---
name: thread-sleep
description: Put this River Pilot thread to sleep until a future time and leave a reminder. Use when the user asks to sleep, snooze, defer, revisit later, or remind them tomorrow or at a named time.
---

# Thread sleep

Use `sleep_thread` to set a reminder for this thread. Sleep starts after your
final reply. What happens at the deadline depends on whether the thread has an
open task: a request from a thread caller (held open across the sleep), an
attached PR with checks pending or failed, an in-progress plan task, or an
unfinished merge. With an open task, River Pilot starts a turn with the reminder as
a scheduled request ("Reminder: …"), the same way a persistent thread wakes.
Without one, River Pilot shows the reminder, marks the thread unread, and uses its
normal notification settings; no agent turn starts, no tools run, no queued
work is dispatched, and no peer event is sent.

1. Call `read_thread` and read `localTime`. Interpret relative dates in that
   local timezone, not UTC. “Tomorrow morning” means tomorrow at 9:00 AM.
   For another unclear time, ask the user. Respect timezone changes and daylight
   saving at the target date; use `date` through `bash` if needed to resolve the
   target date's offset. Do not infer a future offset from today's offset.
2. Write a short reminder naming what the user needs to revisit. Do not turn it
   into instructions for autonomous work.
3. Call `sleep_thread` with `until` as a future RFC3339 timestamp including its
   timezone offset and `reminder` as the reminder text. The tool acts only on
   this thread. Resolve outstanding tools, delegated work, queues, peer updates,
   and human prompts first. Do not discard them to make sleep succeed. On a
   persistent thread none of that applies: the call records a reminder, open
   work stays open, and a later call replaces the earlier reminder.
4. After success, confirm the concrete date, local time, and timezone to the
   user, then end your turn. Do not claim sleep succeeded if the tool refused it.

A new request cancels sleep. Stop, turn failure, restart during the final turn,
and retirement cancel an armed sleep. An active sleep survives restart; an
elapsed deadline produces one reminder when River Pilot resumes. `wake_thread` and
**Wake now** cancel the reminder; on an idle thread with an open task they
deliver the reminder now instead.
