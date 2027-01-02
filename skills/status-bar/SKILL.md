---
name: status-bar
description: Customize River Pilot's status bar widgets by editing status-bar.toml. Use when the user asks to hide, show, reorder, move, or list items in the River Pilot status bar.
---

# Status bar widgets

River Pilot reads status bar customization from `status-bar.toml` beside `config.toml`
on the host the desktop app is attached to, normally
`~/.config/river-pilot/status-bar.toml`, and reloads it live as soon as the file is
saved. Edit it in place and keep the user's other lines and comments.

Three optional keys control the layout:

```toml
# Hide widgets without pinning the rest of the default layout.
hide = ["head", "build"]

# Or set either side explicitly (omit a side to keep its defaults).
left = ["branch", "workspace"]
right = ["running_threads", "active_tools", "backend", "usage_limits", "host", "update", "build"]
```

- `hide`: array of widget IDs to omit from whichever side includes them. Prefer
  `hide` when the user only wants to turn items off, so future default widgets
  still appear.
- `left`: ordered array of widget IDs on the left side. An empty array `[]`
  clears the left side.
- `right`: ordered array of widget IDs on the right side. An empty array `[]`
  clears the right side.
- If only one of `left` or `right` is set, widgets placed on that side are not
  duplicated on the other side's default list.
- Workspace setup notices (preparing, failed, or removed worktree) and the
  notice line (how a `river-pilot://` link went differently) stay visible regardless
  of widget configuration. Errors never show in the status bar.

## Widgets

Default `left`:

- `branch`: Current thread's Git branch (click to copy).
- `workspace`: Current thread's working directory path (click to copy).
- `head`: Current thread's short Git HEAD commit SHA (click to copy).

Default `right`:

- `running_threads`: Count of live running threads across hosts.
- `active_tools`: Count of active tool calls across live threads.
- `backend`: Current thread's model backend route (click to change providers).
- `usage_limits`: Active signed-in provider's remaining usage limit percentages (shown only when a provider reports usage limits; click for full breakdown and reset times). A narrow window shows one limit or only an icon, and hides the widget while a restart or a notice needs the room.
- `host`: Host connection chip and latency (click to open Hosts menu).
- `update`: Staged client update action (`Update client`, shown only when an update is ready).
- `build`: Active update channel (`Main`, `Release`, or `Dev build`, click to open Update settings).

After saving `status-bar.toml`, tell the user what changed.
