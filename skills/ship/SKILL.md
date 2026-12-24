---
name: ship
description: Take a finished branch to a merge-ready PR — get a collaborative review from a reviewer thread, fold its findings in, open the PR, then drive CI and review feedback green. Use when the user invokes /ship, says "pr up", asks to open or put up a PR for the current branch, or asks to get a branch reviewed and shipped.
---

# Ship

The change is done. Before the PR exists, an independent reviewer thread
reads it. Resolve blocking findings with fixes or evidence that addresses
the concern. Then open the PR and follow its checks and review feedback.

Follow the escalation policy in your thread instructions or an installed
policy skill; absent one, ask before anything that leaves the machine,
costs money, or touches production.

## 1. Push and spawn the reviewer

Follow the repository's pre-PR requirements. Commit and push the branch.
Start the independent review and any remaining required local validation in
parallel; neither depends on the other's result. From inside a warp (create
one and assign yourself if you have none), spawn the reviewer as your child:

```
warp spawn {
  relationship: "child",
  role: "reviewer",
  title: "Review: <branch>",
  prompt: <the brief below>
}
```

Omit `model`: River Pilot uses `[review] model`, `gpt-6-astra` by default. Pass a
nickname only when the user named one.

The brief:

```
Review head <head SHA> against target branch <base SHA> in worktree <path>.
Read-only: do not edit, commit, or push. Report both SHAs and their merge base.
Review the committed range (`git diff <base SHA>...<head SHA>`), not the
working tree. Inspect affected
callers, state transitions, and failure paths, not only the changed lines.

For each finding give:
- severity: blocker / should / nit
- file and line
- what is wrong, in one sentence
- the fix, as a diff or exact instruction

Also report what you ran (tests, clippy, type check) and what you did not.
End with the findings grouped by severity, blockers first. No findings is a
valid report; say so in one line.
```

Call `warp wait` on the reviewer and end the turn.

## 2. Fold the findings in

Fix blocking findings or provide evidence that addresses the reported
failure. Ask the reviewer to reassess disputed blockers; unresolved blockers
remain open. Batch or drop nits. Push the result.

Once its report has reached you, River Pilot accepts it as the child's result and
retires the reviewer. If it still awaits your acceptance afterwards, accept it
with `warp finish`; do not retire it yourself. For a re-review after changes, send the same reviewer a new
`warp send { kind: "request" }` with what changed: it comes back to Active for
that request and retires again when it reports.

## 3. Open the PR

Open the PR with a description that leads with what the change does, names
the validation that ran and the reviewed SHA, and records how findings were
resolved. Attach it with `attach_pr`. Reuse successful validation for unchanged
code and the same toolchain; opening the PR does not itself require another
full local suite. Keep the repository's required checks.

Do not assume a draft starts automated review. Check the repository's draft
policy before using a draft to overlap CI with local work. A draft or a green
local review does not replace any required review or validation gate.

## 4. Drive it green

Follow the repository's PR workflow and any installed policy. Read
`pr_status` for mergeability, checks, the reviewed SHA, unresolved threads,
and comments. Use `pr_check_log` for a failed check. Resolve conflicts and
valid findings, run the affected validation, and push authorized fixes.
Retain every required and requested check and review.

Call `watch_pr` and end the turn; its result wakes you when a check fails,
review feedback arrives, or the PR changes. Act on each result rather than
waiting for all checks before fixing a known failure. Recheck the current
head's validation and review before reporting merge-ready. Merging requires
the user's authorization, separate from green checks and review approval.

Once a merge is authorized and every validation or review requested beyond
the repository's required checks has passed or been waived by the user, call
`merge_pr` rather than waiting for required checks. A PR still waiting on
required checks or reviews is armed for auto-merge (outcome `armed`), and
GitHub queues or merges it when its own rules pass. Then call `watch_pr`
with `until: ["closed", "check_failed", "review_changed", "new_comments"]`
and act on each result until it closes; later pushes keep auto-merge armed.
