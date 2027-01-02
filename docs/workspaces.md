# Folders and worktrees

Every thread works in a folder on the host that runs it. A thread can work in
a project's checkout or in a git worktree of its own, on its own branch, so
several threads can change the same repository at once.

## Working folder

On first launch, choose an existing folder on the landing page. River Pilot does not create
a thread or start agent work until that choice is saved. **Settings → General → Workspace →
Default working folder** changes the default for new threads; existing threads keep their folders.
With no default working folder, a new thread joins the selected thread's project, else the
most recently used thread's. The same setting is `defaultWorkspace` in the config file.
The filesystem root is not a valid working folder.

After folder setup, River Pilot creates the welcome thread in that folder.

A thread with no messages offers three starter prompts. Clicking one fills the
composer; nothing is sent until you send it.

Warps do not own a folder or repository — folders belong to each thread, so one warp can
group threads across different repositories. Starting a new thread inside a warp defaults
to a sibling thread's working folder on that host (see [Warps](agents.md#warps)); moving
an existing thread into a warp leaves its folder unchanged.

## Worktree location

**Settings → General → Worktrees** controls where new worktrees are created:

- Next to the original project, named `<project>-<thread>` (default).
- In `$XDG_DATA_HOME/river-pilot/worktrees`, or `~/.local/share/river-pilot/worktrees`
  when `XDG_DATA_HOME` is unset. Settings shows the full resolved path.
- Under an absolute parent directory you enter.

Changes save automatically and apply to the New Thread dialog and the agent's
`create_worktree` tool. An explicit destination overrides the setting. Existing
worktrees do not move. In `config.toml`, set `worktrees.location` to `adjacent`,
`managed`, or `custom`; custom uses `worktrees.directory` as its parent.

## Merged worktree cleanup

**Settings → General → Worktrees → Remove merged worktrees** removes a thread's
worktree once its pull request has merged. It is off by default. While it is on,
the host that runs the threads checks its worktrees a few minutes after it
starts, every hour, whenever the setting changes, and when you choose **Clean up
now**.

A worktree goes only when all of these hold:

- It is a linked worktree that one or more threads on this host use; a main
  checkout never goes.
- Its branch is the head branch of a merged pull request attached to one of
  those threads, and every commit at its `HEAD` is in that pull request or on
  its base branch, so a squash merge counts.
- None of those threads is persistent, working, asleep, being moved to another
  host, or has queued messages, an open request, or a question waiting on you.
- The time chosen in **Remove after the merge and the last turn** (default one
  day) has passed since the later of the merge and the threads' last turn.
- It is not locked with `git worktree lock`, has no checked-out file marked
  `assume-unchanged` or `skip-worktree` (whose edits Git does not show), and
  has nothing **Keep worktrees that have** protects. **Uncommitted changes** (the default) keeps a
  worktree with tracked edits or untracked files; ignored files, such as build
  output and `.env`, are deleted with it. **Any local files** also keeps one
  with ignored files, except dependency caches and build output (`node_modules`,
  `target`, `.venv`, `__pycache__` and the like).

Removal runs `git worktree remove` without `--force`, so Git refuses anything
with changes, and the branch stays. Each thread that used the worktree keeps its
history and shows **Worktree removed after PR #N merged** in its status bar. Its
next message or peer event, or **Recreate now**, creates a fresh worktree in the
same folder on a new branch off the default branch (`<branch>-2`), and the turn
runs there; **Choose folder…** binds the thread elsewhere instead, and
**Dismiss** keeps it on the folder without recreating it. Such a thread can be
deleted, and an idle one does not keep a later cleanup of its folder from
running. A restart recreates nothing on its own. Just before Git deletes
anything, River Pilot checks the setting, the branch, `HEAD` and the files once more,
and no thread can be bound or forked into the folder while it goes. If Git stops
part way, as on a file it cannot delete, the threads get a failed setup naming
the folder rather than a checkout with missing files. While a thread waits on a
removal or a recreation, its setup intent recreates the worktree, so a River Pilot
rolled back to a build without cleanup never leaves it preparing: it recreates
a worktree that is gone, and leaves a failed setup to retry, dismiss or replace
on a folder still in place, whole or partly deleted.

Settings shows when the last check ran and what it did, and **Show worktrees**
lists every worktree it looked at with why it was removed or kept. In
`worktree-cleanup.toml` beside `config.toml`:

```toml
merged = true
afterHours = 24          # 0 removes a worktree at the next hourly check
keep = "uncommittedChanges" # or "anyLocalFiles"
```

## Worktree setup timeout

Worktree setup gives each `git fetch` and `git worktree add` command 600 seconds
(10 minutes). For slower disks or NFS, create `worktree.toml` beside
`config.toml` on the host running the work, normally
`~/.config/river-pilot/worktree.toml`:

```toml
# Allow each slow setup command up to 20 minutes.
timeoutSecs = 1200
```

Restart that host's River Pilot app or `river-pilot-daemon` to apply it. An attached Mac uses
its daemon's setting, not its own. This setting is not hot-reloaded: command
limits and setup waits retain one budget for the lifetime of the host process.
Waits on setup and its delivery lock cover both commands plus 10 minutes.
All other git and gh commands keep their 30-second limits.

`timeoutSecs` must be an integer from 1 to 86400 seconds. A missing file or key
keeps the 600-second default; invalid files report an error. The file follows
`RIVER_PILOT_CONFIG_DIR` or `XDG_CONFIG_HOME` when set. Keep this setting out of
`config.toml`: older builds ignore the separate file without rejecting the rest
of your configuration. Saving settings in the app leaves this file untouched.
