---
name: keybindings
description: Change River Pilot's keyboard shortcuts by editing keybindings.toml. Use when the user asks to rebind, add, remove, swap, or list a River Pilot hotkey or keyboard shortcut.
---

# Keyboard shortcuts

River Pilot reads shortcut overrides from `keybindings.toml` beside `config.toml` on
the host running the work, normally `~/.config/river-pilot/keybindings.toml`, and
applies the file as soon as it is saved. The file holds only overrides; an
action it does not name keeps its default. Edit it in place and keep the user's
other lines and comments.

```toml
send = "mod+enter"
newline = ["enter", "shift+enter"]
open_daily = ""
```

Each line is `action = "chord"` or `action = ["chord", ...]`; `""` or `[]`
unbinds the action. A chord is modifiers and a key joined by `+`: `mod`
(Command on macOS, Control elsewhere), `shift`, `alt`, then one character or
one of `enter`, `tab`, `escape`, `backspace`, `delete`, `space`, `arrowup`,
`arrowdown`, `arrowleft`, `arrowright`, `home`, `end`, `pageup`, `pagedown`,
`f1`–`f12`. Only `select_thread` and `go_to_tab` take `{n}`, meaning the digits 1–9.

An `app` or `menu` action works everywhere, so its chords may not be used by
any other action; a `menu` action takes a single chord. `message`, `plan`, and
`daily` actions clash only within their own scope. To move a chord to another
action, unbind or rebind its current holder in the same edit. River Pilot rejects an
unknown action, an unparseable chord, or a clash: that action keeps its
default, the app shows a "Shortcuts not applied" card, and Settings → Keyboard
lists each rejected entry with its file and line. After saving, tell the user
what changed, and point them to Settings → Keyboard for anything rejected.

## Actions

- `new_thread` (app): New thread. Default `mod+n`.
- `new_thread_dialog` (app): New thread with options. Default `mod+shift+n`.
- `open_search` (app): Search threads. Default `mod+shift+f`.
- `select_thread` (app): Select thread by number (1–9). Default unbound.
- `go_to_tab` (app): Toggle tab 1–9 (selects the tab; pressing the active tab's number collapses the right panel or returns to chat). Default `mod+{n}`.
- `move_thread_up` (app): Move thread up. Default `mod+shift+arrowup`.
- `move_thread_down` (app): Move thread down. Default `mod+shift+arrowdown`.
- `toggle_unread` (app): Mark thread as unread or read. Default `mod+u`.
- `navigate_back` (app): Go back. Default `mod+[`.
- `navigate_forward` (app): Go forward. Default `mod+]`.
- `model_palette` (app): Model picker. Default `mod+/`.
- `cycle_effort` (app): Cycle reasoning effort. Default `mod+.`.
- `cycle_context` (app): Cycle context length. Default `mod+'`.
- `focus_composer` (app): Focus composer. Default `mod+l`.
- `quote_selection` (app): Quote the selected transcript text in the message. Default `mod+e`.
- `stop` (app): Stop the turn. Default `mod+\`.
- `stop_all` (menu): Stop all threads. Default `mod+shift+.`.
- `toggle_sidebar` (app): Toggle thread list. Default `mod+b`.
- `toggle_record` (app): Toggle record pane. Default `mod+alt+b`.
- `toggle_mirror` (app): Mirror layout. Default `mod+shift+m`.
- `open_work_log` (app): Open Work Log. Default unbound.
- `open_instructions` (app): Open Instructions. Default unbound.
- `open_plans` (app): Open Plans. Default unbound.
- `open_briefs` (app): Open Briefs. Default unbound.
- `open_needs` (app): Open Status board. Default unbound.
- `open_prs` (app): Open PRs. Default unbound.
- `open_daily` (app): Open Daily. Default unbound.
- `open_scratchpad` (app): Open Scratchpad. Default unbound.
- `open_file` (menu): Open file. Default `mod+o`.
- `quick_open` (menu): Quick open. Default `mod+p`.
- `save` (menu): Save the open document. Default `mod+s`.
- `close_tab` (menu): Close tab. Default `mod+w`.
- `settings` (menu): Settings. Default `mod+,`.
- `refresh_thread` (menu): Refresh thread and connection. Default `mod+r`.
- `refresh_all` (menu): Refresh everything. Default `mod+shift+r`.
- `send` (message): Send the message. Default `enter`, `mod+enter`.
- `newline` (message): New line in a message. Default `shift+enter`.
- `build_plan` (plan): Build the plan. Default `mod+enter`.
- `daily_toggle` (daily): Daily: check or uncheck. Default `mod+enter`.
- `daily_indent` (daily): Daily: indent. Default `tab`.
- `daily_outdent` (daily): Daily: outdent. Default `shift+tab`.
