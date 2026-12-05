---
name: persist
description: Make this River Pilot thread persistent so it never idles, or stop it being persistent. Use when the user invokes /persist, asks the thread to keep watch, stay alive, keep checking, or run as a standing agent, or asks to stop persisting.
---

# Persist

Call `persist` with `{ "enabled": true }` to make this thread persistent, or
`{ "enabled": false }` to stop. Add `tick_minutes` to change the safety-net
interval from its default of 60 minutes. The tool acts only on this thread.

A persistent thread is never idle. Events are the hot path: a user message,
an answer, or a peer event wakes it at once and clears the armed tick. The
tick is the safety net: when nothing woke the thread for the whole interval,
plus a fixed per-thread delay of up to 10 minutes that keeps threads from
ticking together, River Pilot starts a turn with a tick prompt. Each idle re-arms
the tick.

The contract for every turn, tick or event:

1. Read your scratchpad: what you are waiting on, what you promised, what is
   due.
2. Check those things: PRs, child threads, peer events, deadlines.
3. Act on anything that moved. Do not invent work; a quiet tick ends silently.
4. Update the scratchpad so the next turn starts from the truth.
5. End your turn. Idle on a persistent thread never alerts the user; use
   `notify_user` for anything they must see.

Use `sleep_thread` for a follow-up at a known time; its deadline takes
precedence over the tick and its reminder arrives as a request that starts a
turn. On a persistent thread it is a reminder, not a sleep: it succeeds with
delegated children, queued work, and peer events outstanding, and the thread
keeps waking on events until the deadline. On a non-persistent thread the reminder starts a turn only if the thread
has an open task (a thread caller's request, a PR still checking, a plan task
in progress); a pure reminder posts a card and does not. A failed turn re-arms the tick with backoff (1, 2, 4… minutes, capped at
the interval). Stop pauses persistence until the next human message or
Resume. Retiring the thread clears it.

After the call, confirm the interval to the user in one line and end your
turn.
