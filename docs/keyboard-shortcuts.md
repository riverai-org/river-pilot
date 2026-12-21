# Keyboard shortcuts

Every River Pilot shortcut is an action bound to one or more chords. The defaults are
built in. To change one, edit **Settings → Keyboard**, or write the action into
`keybindings.toml` beside `config.toml` on the host running the work, normally
`~/.config/river-pilot/keybindings.toml`:

```toml
send = "cmd+enter"           # Enter no longer sends
newline = "enter"
stop = ["cmd+\\", "cmd+shift+k"]
open_plans = "ctrl+p"
open_daily = ""              # unbound
```

The file holds only your overrides; an action it does not name keeps its
default. A chord is modifiers and a key joined by `+`: `cmd` (Command),
`ctrl` (Control), `shift`, and `alt` (`option`). The key is one character or
one of `enter`, `tab`, `escape`, `backspace`, `delete`, `space`, `arrowup`,
`arrowdown`, `arrowleft`, `arrowright`, `home`, `end`, `pageup`, `pagedown`,
`f1`–`f12`.
`select_thread` and `go_to_tab` take `{n}` for the digits 1–9, as in `cmd+{n}`. `""` or `[]`
unbinds an action. Matching ignores case. A shifted punctuation or digit key
matches under either of its characters, so `cmd+shift+/` and `cmd+shift+?`
both mean ⌘?: macOS reports that key as `/` and other platforms as `?`, and
either spelling matches both. Chords are compared as written, so the two
spellings may be bound to different actions; then the one spelled as the
reported character wins. A chord without Shift keeps its character: `cmd++`
is the keypad plus.

Command and Control are separate modifiers: `cmd+k` and `ctrl+k` are
different chords and may run different actions. A Control chord nothing is
bound to is left to macOS, so ⌃A, ⌃E, and ⌃K keep editing text. `mod`, which
River Pilot wrote before Control had a name of its own, still means Command, as does
`command`; `control` means Control. Those earlier builds read `ctrl` as
Command, so a `ctrl` chord written by hand for them is now a Control chord. On
other platforms `cmd` and `ctrl` are both Control.

River Pilot applies the file as soon as it is saved; an attached Mac uses its
daemon's file. An entry with an unknown action, a chord River Pilot cannot parse, or
a chord another action already uses is not applied: that action keeps its
default, the app shows a "Shortcuts not applied" card until the file is
fixed, and Settings → Keyboard lists each entry with its file and line.

Each action has a scope. `app` shortcuts work anywhere in the window and
`menu` shortcuts are native menu accelerators, so neither may share a chord
with any other action. A `menu` action takes a single chord, since the menu
shows one. `message` shortcuts work in the composer, a queued message's
editor, and a question's answer box; `plan` in the plan editor; `daily` in the
Daily outline. These clash only within their own scope. Arrow keys, Home/End,
Enter and Escape inside lists, menus, tabs, and dialogs, a question's option
letters, and text editing keys such as undo are not configurable.

The image and diagram viewer (an enlarged image or Mermaid diagram) has fixed
keys of its own, which are not `keybindings.toml` actions: `+` and `-` zoom the
picture, `0` fits it, `1` shows it at actual size, and the arrow keys move a
zoomed picture. Left and Right step to the thread's other images while the
image isn't cut off at the sides. These zoom the picture, not the window:
`zoom_in`, `zoom_out` and `zoom_reset` below, with ⌘ or Ctrl, zoom the whole UI.

The menu bar's **View** and **Go** menus run `app` actions, and its **Thread**
menu lists the actions of the right-click menu for the thread on screen. These
items show no shortcut: the window reads `app` shortcuts itself, so a key still
reaches one handler.

Older builds ignore `keybindings.toml`. Shortcuts in the `[keys]` table of
`config.toml`, which older builds read, still apply beneath it. Settings →
Keyboard writes each change to both files when older builds know the action,
so a rollback keeps your shortcuts. A build from before Control had a name of
its own reads a `ctrl` chord as Command, and such an app attached to a newer
host leaves out a Control chord whose Command form another action uses.

| Action                 | Scope   | Default                         | What it does                                         |
| ---------------------- | ------- | ------------------------------- | ---------------------------------------------------- |
| `new_thread`           | app     | `cmd+n`                         | New thread                                           |
| `new_thread_dialog`    | app     | `cmd+shift+n`                   | New thread with options                              |
| `import_sessions`      | app     | unbound                         | Import Claude Code or Codex sessions                 |
| `new_debug_thread`     | app     | `cmd+shift+d`                   | New debug thread on this machine                     |
| `command_palette`      | app     | `cmd+k`                         | Command palette                                      |
| `open_search`          | app     | `cmd+shift+f`                   | Search threads                                       |
| `find_in_chat`         | app     | `cmd+f`                         | Find in the conversation                             |
| `select_thread`        | app     | unbound                         | Select thread by number (1–9)                        |
| `go_to_tab`            | app     | `cmd+{n}`                       | Toggle workspace tab 1–9 (collapses the side panel or returns to chat on repeat) |
| `previous_tab`         | app     | unbound                         | Switch to the previous workspace tab                 |
| `next_tab`             | app     | unbound                         | Switch to the next workspace tab                     |
| `search_tabs`          | app     | `cmd+shift+a`                   | Search tabs                                          |
| `move_thread_up`       | app     | `cmd+shift+arrowup`             | Move thread up                                       |
| `move_thread_down`     | app     | `cmd+shift+arrowdown`           | Move thread down                                     |
| `toggle_unread`        | app     | `cmd+u`                         | Mark thread as unread or read                        |
| `navigate_back`        | app     | `cmd+[`                         | Go back                                              |
| `navigate_forward`     | app     | `cmd+]`                         | Go forward                                           |
| `model_palette`        | app     | `cmd+/`                         | Model picker                                         |
| `cycle_effort`         | app     | `cmd+.`                         | Cycle reasoning effort                               |
| `cycle_context`        | app     | `cmd+'`                         | Cycle context length                                 |
| `cycle_favorite_model` | app     | `cmd+shift+?`                   | Cycle favorite models                                |
| `cycle_host`           | app     | `cmd+;`                         | Cycle host                                           |
| `focus_composer`       | app     | `cmd+l`                         | Focus composer                                       |
| `quote_selection`      | app     | `cmd+e`                         | Quote the selected text in the message               |
| `stop`                 | app     | `cmd+\`                         | Stop (kill the thread…)                              |
| `stop_all`             | menu    | `cmd+shift+.`                   | Stop all threads                                     |
| `toggle_sidebar`       | app     | `cmd+b`                         | Toggle thread list                                   |
| `toggle_record`        | app     | `cmd+alt+b`                     | Toggle record pane                                   |
| `toggle_mirror`        | app     | `cmd+shift+m`                   | Mirror layout                                        |
| `toggle_split`         | app     | `cmd+alt+v`                     | Split view: open the last thread beside, or close    |
| `focus_left_pane`      | app     | `cmd+alt+arrowleft`             | Split view: focus the left pane (or previous tab when unsplit) |
| `focus_right_pane`     | app     | `cmd+alt+arrowright`            | Split view: focus the right pane (or next tab when unsplit)    |
| `close_pane`           | app     | `cmd+alt+w`                     | Split view: close the focused pane                   |
| `swap_panes`           | app     | unbound                         | Split view: swap sides                               |
| `zoom_in`              | app     | `cmd+=`, `cmd+shift++`, `cmd++` | Enlarge the whole UI                                 |
| `zoom_out`             | app     | `cmd+-`                         | Shrink the whole UI                                  |
| `zoom_reset`           | app     | `cmd+0`                         | Reset UI zoom to 100%                                |
| `open_work_log`        | app     | unbound                         | Open Work Log                                        |
| `open_instructions`    | app     | unbound                         | Open Instructions                                    |
| `open_plans`           | app     | unbound                         | Open Plans                                           |
| `open_briefs`          | app     | unbound                         | Open Briefs                                          |
| `open_needs`           | app     | unbound                         | Open Status board                                    |
| `open_prs`             | app     | unbound                         | Open PRs                                             |
| `open_daily`           | app     | unbound                         | Open Daily                                           |
| `open_analytics`       | app     | unbound                         | Open Analytics                                       |
| `open_simulator`       | app     | unbound                         | Open Simulator                                       |
| `open_scratchpad`      | app     | unbound                         | Open Scratchpad                                      |
| `open_file`            | menu    | `cmd+o`                         | Open file                                            |
| `quick_open`           | menu    | `cmd+p`                         | Quick open                                           |
| `save`                 | menu    | `cmd+s`                         | Save the open document                               |
| `close_tab`            | menu    | `cmd+w`                         | Close tab                                            |
| `close_other_tabs`     | app     | unbound                         | Close other tabs                                     |
| `settings`             | menu    | `cmd+,`                         | Settings                                             |
| `refresh_thread`       | menu    | `cmd+r`                         | Refresh thread and connection                        |
| `refresh_all`          | menu    | `cmd+shift+r`                   | Refresh everything                                   |
| `send`                 | message | `enter`, `cmd+enter`            | Send the message                                     |
| `newline`              | message | `shift+enter`                   | New line in a message                                |
| `send_after_turn`      | message | `tab`                           | Send after the turn (when Send after the turn is on) |
| `build_plan`           | plan    | `cmd+enter`                     | Build the plan                                       |
| `daily_toggle`         | daily   | `cmd+enter`                     | Daily: check or uncheck                              |
| `daily_indent`         | daily   | `tab`                           | Daily: indent                                        |
| `daily_outdent`        | daily   | `shift+tab`                     | Daily: outdent                                       |

⌘+ (or ⌘=) and ⌘− scale the whole window's content in 10-percentage-point
steps, from 50% to 200%; ⌘0 resets it to 100%. Use Ctrl instead of Command
on other platforms. Zoom includes the sidebar, chat, editors, and dialogs,
without changing their font settings. The desktop remembers its zoom locally
across restarts, independently of the host running the work. **Settings →
Appearance → Text → Window text size** chooses the same zoom from a menu. If an HTML preview
has keyboard focus, click outside the preview before using the zoom shortcuts. `quote_selection`
works there: it quotes the text selected in the preview. A chord the preview acts on itself, such
as `space`, which scrolls it, keeps doing that there.

On older macOS WebKit versions, small text stops shrinking at about 9 screen
pixels even as the rest of the layout shrinks. This is a
[WebKit zoom limitation](https://github.com/WebKit/WebKit/commit/006da4a5c5bdb70f48561d57b8574763ad72076e),
not a change to River Pilot's font settings. Newer WebKit versions scale that text
proportionally too.
