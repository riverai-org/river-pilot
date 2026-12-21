# Appearance

Themes, your own themes, text sizes, and how agents may style warps and
threads.

## Themes

**Settings → Appearance → Theme** chooses a palette: Mac (the default), River Pilot,
Sakura, Clearwater, or Genesis. Setup offers the same choice, under the working folder
it asks for. Each theme is shown as the window in miniature, drawn in that
theme's colours and the current mode. Pointing at a theme shows it on the
whole window; clicking keeps it. Every theme has a light and a dark:
**Appearance → Mode** chooses Auto, Light or Dark. The choice is per machine (`river-pilot-palette`
in the window's local storage), like the mode. [Your own theme](#your-own-theme)
adds to the list from a file.

Mac and Sakura are drawn on glass; River Pilot, Clearwater and Genesis are solid
(`glass` in `palettes`, `apps/desktop/src/colorTheme.ts`, sets `data-glass`). On glass,
menus, popovers, tooltips and dialogs are translucent and blur what is under
them. On macOS the title bar, the thread list and the status bar also show the
desktop behind the window, blurred: the window asks macOS for that effect
while one of those themes is on and gives it back for a solid one. Mac lets the most
through; the others keep more of their own colour. Where a window
cannot blur what is behind it, the chrome stays solid.

Sakura is cherry blossom: pinks on blush white, and in dark, pink on black.
The grounds are black, and pink carries the accent, the lines, the fills and
the quieter text. A branch with a few blossoms is drawn at the foot of the
thread list (`apps/desktop/src/sakura.svg`), behind whatever is there.

Clearwater is one quiet ground: the thread list, the panes and the
conversation share the canvas, white in light and a near-black grey in dark,
with Mac's text, accent and state colours. It draws fewer lines: the line
between the thread list and the chat shows only while the pointer is over the
thread list, and a document's path has no rule under it. The title bar, the
tab strip and a split pane's bar keep theirs, and the conversation scrolls
under them. A warp is a faint wash of its colour with no outline, its small
spaced name, counts and controls tinted toward the colour; its threads read as
they do outside a warp, in the text colour. A warp's own background, outline
and name and thread colours give way to the wash, while its accent, fonts and
sizes apply. The warp toggles, thread icons and the Backlog and Retired carets
share one column, and Backlog and Retired are rounded rows with no rule above
them.

Genesis (`sortie` in the code and in what it saves) is a console display. Its grounds are black, with a hot orange for
primary controls and the Chief of Staff, warm white text over sea-green lines,
yellow for what is at work, violet for what is chosen, a signal green for what
is new or done, pink for what has gone wrong, and red for what waits on you;
by day it is the same console in violet and green, with black ink. Its panels are square and its labels
sit in small-cornered boxes. Titles are set as title cards in an extra-bold
Mincho serif squeezed narrow: Fontworks' Matisse EB where the machine has it
installed (a commercial face, named in the stylesheet and never shipped), and
Times New Roman Bold where it does not. Labels and the thread list's names are
condensed Helvetica capitals; times and counts are in the window's mono; and
what is read, a reply, a message, a control's own words, is Helvetica upright.
In a conversation, what a turn did is a small readout in capitals, a reply's
lists are ticked off with an accent square, and a file it names is in mono.
The Overview, Pull requests, History and Inbox pages are set the same way
(`apps/desktop/src/sortie/pages.css`): a page's name is a title card over its
count; a row of choices, a button, a kind and a state are labels; a thread or
a pull request is named as the thread list names a thread; the choice made in
a row of them is boxed in the accent; and each total on the Overview is a
gauge in the colour the display gives that count. An
agent at work has a segmented bar stepping along under its name, one that
waits for you is tagged HOLD in red and one that failed FAULT, and approvals
and the Chief of Staff's decisions are taped off with a red hazard stripe.
The message box is bracketed at its corners, and where the open thread is in
a warp it is that warp's: bracketed, edged and tinted in the warp's colour
(`apps/desktop/src/sortie/openWarp.ts`).
The thread that is chosen and the tab that is open are each boxed in the
accent. The Chief of Staff's mark is the console's own, three arms inside two
rings, wherever the window draws it. Warps take the console's own colours.
Its rules are a file of their own, `apps/desktop/src/sortie.css`.

Genesis lays the model picker out its own way
(`apps/desktop/src/sortie/models.css`; the picker itself is unchanged): the
models stand in columns, one to a provider and each in a colour of its own,
the fifth provider starting again under the first, and a search is one list.
Under them the choice sits in three joined boxes about a hexagon, the model
over its reasoning effort and its context window, and in each the option
chosen is the box that is filled. A model the thread's host cannot run is
struck through in red with why under it.

Behind the conversation Genesis draws the fleet
(`apps/desktop/src/sortie/console.ts`): a ring over a hex floor with a corner
for each warp, a line from each corner down to that warp's relay, and a cell
on the floor for each agent in the colour of its state, with counts, a clock
and each warp's load beside the text. It is drawn from what the thread list
shows, a dozen times a second on a timer and never on an interaction's path.
It stops while the window is hidden, and it and the theme's bars and blinks
hold still under Reduce Motion. Beside the text it also draws the Chief of
Staff's figure, rings turning about three arms, each arm a ladder whose rungs
fill with what it counts: the agents in flight, what waits on you, and what
has finished unread. The Overview has a picture of its own
instead, under its totals (`apps/desktop/src/sortie/OverviewDisplay.tsx`,
drawn by `overviewDraw.ts` from `fleet.ts`). A globe is the fleet now: a ring
for each warp, an arc on it for each agent in the colour of its state, and a
sphere inside for the Chief of Staff, with a mark falling to it each time an
agent reports a step. Beside it, or under it where the page is narrow, a feed
is the last three minutes: above its line the agents in flight, a band to a
warp, and below it the steps they reported a minute, with a scale and the
totals now. Both are read from the window's own rows, noted once a second and
kept only in memory. Genesis also sounds
(`apps/desktop/src/sortie/sound.ts`, played by `cues.ts`), and sparingly: a
click when you send, open a thread or a page, or press a button that answers
something; and a short figure for news. Of the open thread it says all its
news: that it has finished, that it now waits on you (the alarm), that it has
failed. Of every other thread it says only a wait or a failure, and each of
those at most once in twenty seconds however many threads say it. Nothing
sounds for the work itself.
Every sound is made in the window as it plays, with no audio file behind it.
The speaker beside the status bar's pin turns them off and on; the choice is
saved on this device (`river-pilot-sortie-sound`) and kept when history is deleted.
A build may carry a picture in
`apps/desktop/src/sortie/local/`, which is not in the repository: `title.png`,
the build's mark. The window keeps it out of sight for whoever finds it
(`apps/desktop/src/sortie/egg.ts`): three quick clicks on Genesis's tile in
Settings bring it up over the window for a few seconds.

Genesis has two versions (`apps/desktop/src/sortie/version.ts`), chosen from
a strip of tabs in the title bar and saved on this device
(`river-pilot-sortie-version`); the tabs wait until setup is done. Full (saved
as `default`) is the window for work: nothing blinks, flickers or glows. Behind the whole
conversation it draws the open thread's own turn, faintly, and fainter still
under the text: a figure whose ring has twelve places, one for each step the
thread takes, a thought, a tool's call or words written, its cells as many as
the step was long and a tool's burning until it answers, with a ring going out
over the floor as each lands. The steps take places as far round the ring from
each other as they can, the ring's middle is lifted into a peak, and when the
turn ends the figure stays as the turn left it. A new prompt draws its lines
out again from that peak, and one sent into a turn under way starts the figure
again.

A small picture of the figure heads the readouts at the pane's right (or,
where the pane has no room for it, an eye stands after the tabs). Pressed, it
turns the pane to the display (`apps/desktop/src/sortie/watch.ts`): the figure
comes to its full strength, each step under its own words while the turn runs, the conversation's
text goes small into that picture's box, and the message box stays. The
thread's latest prompt is written beside the peak and its latest reply over
the message box, set as the chat set it, in the display's letters; a new one is
written out a letter at a time. The reply is rolled with the wheel, the figure
is turned by a drag and keeps turning a moment when let go, and Escape or the
same button turns back. The crossing either way takes a fifth of a second, and
none of this is saved: another thread or a restart is the chat again.

The fleet's own readouts, its counts, load and the Chief of Staff's figure,
are on the Chief of Staff's thread alone, and the line under an agent at work
is drawn only under the open thread and, for a few seconds, under one that has
just gone to work (`apps/desktop/src/sortie/launches.ts`). Calm has no display
behind the conversation and nothing moving in the list.

On macOS the running app's Dock icon is the theme's own while a window wears
the theme (`apps/desktop/src-tauri/src/dock_icon.rs`, from
`apps/desktop/src-tauri/icons/Sortie.icon`), and the app's own again when the
theme comes off or the app quits. Finder, and the Dock while the app is not
running, show the app's own icon.

A theme is values for the colour variables in `apps/desktop/src/style.css` and little else
(`apps/desktop/src/themes.css`): surfaces, text, the accent, the edge of a control, the
state colours, and where a theme needs them, code colours. The glass,
Sakura's blossoms and Clearwater's lines and warps are the only
rules in the file that are not values; Genesis's are in `sortie.css`.
`apps/desktop/tests/theme-contrast.test.ts` measures every text pair the window draws in
each theme and mode at 4.5:1, and the edge of a control at 3:1. Each block
names `.theme-swatch` beside the root, which is how a miniature wears its own
theme inside a window wearing another; `apps/desktop/tests/theme-swatch.test.tsx` holds
every theme to that.

### Your own theme

Put a JSON file in `~/.config/river-pilot/themes/` (under `$XDG_CONFIG_HOME` when
that is set) and it appears in **Settings → Appearance → Theme** after the
built-in themes, with a miniature in its own colours. **Appearance → Your
own themes** names the folder and opens it. River Pilot reads the folder at startup, when
Appearance opens, and when the window comes back to the front. The folder is
on the machine the window runs on, like the choice.

```json
{
  "name": "Dusk",
  "glass": false,
  "light": {
    "canvas": "#fbfaff",
    "sidebar": "#f1eef9",
    "panel": "#f6f4fc",
    "surface": "#f4f1fb",
    "hover": "#e9e4f5",
    "selected": "#ddd6ef",
    "text": "#1d1830",
    "muted": "#514a68",
    "subtle": "#5c5574",
    "border": "#ddd8ea",
    "control": "#827b99",
    "accent": "#5b3fc0",
    "accent-hover": "#4a31a3",
    "accent-ink": "#ffffff",
    "unread": "#5b3fc0",
    "warning": "#855600",
    "success": "#1a7741"
  },
  "dark": {
    "canvas": "#17141f",
    "sidebar": "#120f19",
    "panel": "#15121c",
    "surface": "#1f1b2a",
    "hover": "#282336",
    "selected": "#322c44",
    "text": "#eeeaf6",
    "muted": "#b9b2cc",
    "subtle": "#a59dba",
    "border": "#352f47",
    "control": "#7a7391",
    "accent": "#b9a5ff",
    "accent-hover": "#cdbfff",
    "accent-ink": "#17141f",
    "unread": "#b9a5ff"
  }
}
```

- `name` is the tile's label, up to 40 characters.
- `light` and `dark` set colours by variable. Both are optional, and so is
  every variable: what a file leaves out is River Pilot's colour for that mode.
- `glass` is optional. `true` draws the theme on glass as the built-in themes
  are; without it the theme is solid.

The variables are the ones the built-in themes set:

| Variables                                                                                          | What they colour                                                              |
| -------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------- |
| `canvas`, `sidebar`, `panel`, `surface`                                                            | The conversation, the chrome, panes, and raised surfaces such as the composer |
| `hover`, `selected`                                                                                | A row under the pointer, and the chosen one                                   |
| `text`, `muted`, `subtle`                                                                          | Text, from strongest to quietest                                              |
| `border`, `control`                                                                                | Dividers, and the edge of a button or a field                                 |
| `accent`, `accent-hover`, `accent-ink`                                                             | Send and other primary buttons, and the text on them                          |
| `unread`                                                                                           | The unread dot and the selected thread's tint                                 |
| `selection-bg`, `selection-text`                                                                   | Selected text                                                                 |
| `error`, `warning`, `success`, and each with `-bg`                                                 | State colours and their tinted grounds                                        |
| `overlay`                                                                                          | The scrim behind a dialog                                                     |
| `syntax-keyword`, `syntax-string`, `syntax-literal`, `syntax-name`, `syntax-invalid`, `syntax-tag` | Code                                                                          |

A colour is hex (`#rgb`, `#rrggbb`), `rgb()`, `hsl()` or `oklch()` with
numbers in it. Names, `var()`, `calc()` and anything else are refused. Only
`overlay` may be see-through (`#rrggbbaa` or an alpha). A file is at most
64 KB, and the first 64 files by name are read.

A file that is not a theme does not load and does not stop the others:
**Your own** lists it with the reason, such as `notes.json is not a theme.
One colour is not a hex, rgb(), hsl() or oklch() colour. It is dark.canvas.`
The same list names a theme's pairs that are below the bar the built-in
themes are held to, text at 4.5:1 and the edge of a control at 3:1, counting
only pairs the file has a hand in. That theme still loads. If the chosen
theme's file goes, the window returns to Mac, and to the theme when the file
is back.

A file sets colours and nothing else. River Pilot reads each colour and sets its own
hex for it on the window (`apps/desktop/src/userTheme.ts`); no text from a file reaches a
stylesheet. The shell reads only this folder and takes no path from the window
(`apps/desktop/src-tauri/src/themes.rs`).

## Font sizes

**Settings → Appearance → Editor → Editor font size (px)** controls code and
Markdown source editors (11 px by default). Editor line spacing is
independent of font size. **Settings → Appearance → Text → Chat text size
(px)** controls message text and the chat input (14 px by
default); chat headings, captions, and tool output scale proportionally.
Neither setting changes sidebar, toolbar, status-bar, or rendered document
preview fonts. Both font sizes accept 8–32 px, including fractional values.

Editor preferences keep their existing `editor.fontSize` and `editor.lineHeight`
keys in `config.toml`. Chat size is saved as `fontSize` in `chat.toml` beside it,
with live reload. An attached desktop uses its daemon's settings. Older builds
ignore the separate file on rollback; a desktop attached to a daemon without
chat-font support keeps the original 14 px chat text and hides the control.

## Chat text direction

**Settings → Appearance → Text → Chat text direction** sets how chat messages,
decision cards, and message boxes lay out text: **Left to right** (the default),
**Automatic** (each paragraph, list, quote, and input follows its own script),
or **Right to left**. Changes apply immediately through live config reload and
persist on restart. Application chrome — the sidebar, toolbars, bubble sides,
and controls — stays left to right. Code blocks, inline code, math, tables,
file references, PR links, and attachment labels stay left to right with bidi
isolation so technical text stays readable inside mixed-language prose, while
prose links and table cells follow their own script's direction.

The setting is saved as `mode = "ltr"`, `mode = "auto"`, or `mode = "rtl"` in
`chat-direction.toml` beside `config.toml`. It lives in its own file because
older builds reject unknown keys in `config.toml` and `chat.toml`; rolling back
keeps the rest of your configuration readable. A desktop attached to a daemon
without this setting hides the control and keeps left-to-right behavior.

## Full-width tables

Chat text sits in a column at most 760 px wide, so a wide table scrolls
sideways even when the chat pane has room to spare. **Settings → Appearance
→ Text → Tables in a reply → Full width** (off by default) lets a table in an agent's reply use the
whole width of the chat pane. A table that fits the text column stays where it
is. A wider one stays centered on the column, growing equally to both sides
until it meets an edge of the pane, and scrolls once it is wider than the pane.
Tables nested in lists or quotes, and tables in other messages, stay in the
column.

The setting is saved as `fullWidth` in `chat-tables.toml` beside `config.toml`,
with live reload. It has its own file because older builds reject unknown keys
in `chat.toml`. A desktop attached to a daemon without this setting hides the
control and keeps tables in the column.

## Folding idle threads

In each sidebar group, quiet threads unused for an hour fold behind an **idle**
row once the group holds more than four of them alongside other threads.
**Settings → Appearance → Layout → Fold idle threads in the thread list**
(`foldIdle` in `sidebar.toml`, on by default) turns this folding off so every
thread stays listed with no fold row. The [Needs you tab](#the-needs-you-tab),
where shown, filters as before.

The setting is saved as `foldIdle` in `sidebar.toml` beside `config.toml`, with
live reload. Older builds ignore the separate file on rollback; a desktop
attached to a daemon without this setting hides the control and keeps folding
idle threads. The Android and iOS apps offer the same toggle under **Settings →
Appearance**, saved locally on each phone.

## The Needs you tab

The thread list shows every thread. **Settings → Appearance → Layout → Show
the Needs you tab in the sidebar** (off by default) puts an **All** / **Needs
you** switch above it. **Needs you** lists only the threads that wait on you
or failed, the most pressing first, with a count of them on the tab; the open
thread stays in view. The switch keeps its choice on this device. Turning the
setting off shows every thread again, and the switch comes back on **All**.

The setting is saved as `needsYou` in `sidebar-tabs.toml` beside `config.toml`,
with live reload. It has its own file because older builds reject unknown keys
in `sidebar.toml`. A desktop attached to a daemon without this setting hides the
control and shows no switch.

## Status bar widgets

The status bar is composed of widgets split into a `left` section and a `right`
section. By default:

- `left`: `branch`, `workspace`, `head`
- `right`: `running_threads`, `active_tools`, `backend`, `usage_limits`, `host`, `update`, `build`

`running_threads` and `active_tools` show the live counts across hosts in the
same muted style as host latency; a narrow window leaves them out. To hide,
reorder, or move widgets, edit `status-bar.toml` beside `config.toml` (with live
reload), or ask an agent:

```toml
hide = ["head", "build"]
```

You can also set `left = [...]` or `right = [...]` explicitly; omitting a side
keeps its defaults without duplicating widgets placed on the other side. Unknown
widget names are skipped so rolling back across widget additions stays safe.
Workspace setup notices and quiet reported errors stay visible regardless of
widget settings, and the update control never gives way to the other widgets.

## Status bar pin

The pin at the right end of the status bar keeps the bar shown, which is the
default. Click it to unpin: the bar hides at once and gives its row to the
panes, and only the pin stays, as a small tab in the same place on the window's
bottom edge. Once the pointer has left the tab, pointing at it again shows the
bar over the panes; it stays while the pointer is on the bar or the tab, or one
of the bar's menus is open, and hides shortly after the pointer leaves. Click
the tab while the bar shows to pin it again. The choice is saved on this
device.

## Warp styling

**Settings → Agent → Sidebar → Let agents style warps and threads**
(`warpStyling`, off by default)
gives agents the `style_warp` and `style_thread` tools and lists the built-in
`warp-style` skill. With it off, agents see none of them. The change applies to
each thread's next turn.

Ask an agent to restyle a warp and it sets any of: the font, size, and color of
the warp name and of its thread names, and the warp's background, outline, and
accent colors. Ask it to restyle a thread and it sets that thread's name color,
font, and size and its row background; a thread's style takes precedence over
its warp's. Unset properties keep the theme's look. Colors are CSS colors
without `url()` or `var()`; sizes are 8–32 pixels. `reset: true` returns a warp
or thread to the theme. Styles are saved with the warp or thread, survive
restarts and archive restores, and stay when the setting is turned off. Forks
start unstyled.
