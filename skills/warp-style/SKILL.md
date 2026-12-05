---
name: warp-style
description: Change how River Pilot warps and threads look in the sidebar with the style_warp and style_thread tools — fonts, font sizes, and colors of warp and thread names, plus warp background, outline, and accent colors and a thread row background. Use when the user asks to restyle, recolor, theme, highlight, or change the fonts of a warp or thread.
---

# Warp and thread style

`style_warp` sets how one warp looks in the sidebar; `style_thread` sets how
one thread's row looks. They change nothing else: not names, membership, or
work.

## style_warp

- `warp`: the warp ID from `warp list`. Omit it for this thread's warp.
- `style`: the properties to set. Omitted properties keep their current values.
- `reset: true` clears the warp's style before applying `style`. Send
  `{"reset": true}` alone to return the warp to the theme's look.

`warp list` shows each warp's current `style` when it has one. Read it before
changing one property of several, and to remove one property: send `reset` with
the properties to keep.

| Property      | What it styles                              | Value                     |
| ------------- | ------------------------------------------- | ------------------------- |
| `nameFont`    | Warp name                                   | CSS font-family list      |
| `nameSize`    | Warp name                                   | Pixels, 8–32 (default 10) |
| `nameColor`   | Warp name                                   | CSS color                 |
| `threadFont`  | Thread names in the warp                    | CSS font-family list      |
| `threadSize`  | Thread names in the warp                    | Pixels, 8–32 (default 13) |
| `threadColor` | Thread names in the warp                    | CSS color                 |
| `background`  | Fill behind the warp                        | CSS color                 |
| `outline`     | Border around the warp                      | CSS color                 |
| `accent`      | Selected thread, drop target, warp controls | CSS color                 |

Unset `nameColor` follows `accent`, and unset `accent` uses the warp's palette
color, so setting `accent` alone recolors the warp consistently.

## style_thread

- `thread`: any thread ID. Omit it for this thread. A peer's ID comes from
  `warp list`; otherwise ask the user which thread they mean.
- `style`, `reset`: as for `style_warp`.

| Property     | What it styles   | Value                     |
| ------------ | ---------------- | ------------------------- |
| `color`      | Thread name      | CSS color                 |
| `font`       | Thread name      | CSS font-family list      |
| `size`       | Thread name      | Pixels, 8–32 (default 13) |
| `background` | The thread's row | CSS color                 |

A thread's style takes precedence over its warp's `threadColor`, `threadFont`,
and `threadSize`; unset properties fall back to the warp's, then the theme's.
The selected and hovered row still show the selection highlight over
`background`. `read_thread` shows a thread's current `style`; forks start
unstyled.

## Values

- Colors: `#hex` (3, 4, 6, or 8 digits), a CSS color name, or `rgb()`, `hsl()`,
  `hwb()`, `lab()`, `lch()`, `oklab()`, `oklch()`. Use an alpha channel for
  backgrounds, such as `oklch(0.6 0.12 250 / 12%)`, so the thread rows stay
  readable in both light and dark themes. `url()` and `var()` are rejected.
- Fonts: family names separated by commas, quoted when they contain spaces if
  you like, ending in a generic family: `"Avenir Next, Helvetica, sans-serif"`.
  The font must be installed on the computer that shows the River Pilot window;
  otherwise the next family applies.

A rejected value saves nothing and returns the reason. A color the app cannot
render falls back to the default for that property.

Styles are the user's choice. Change a warp's or thread's style only when the
user asks, and keep the requested change; do not restyle others to match.
