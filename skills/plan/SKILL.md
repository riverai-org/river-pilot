---
name: plan
description: Research and maintain a reviewable implementation plan until the user authorizes implementation. Use when the user asks for a plan, wants the approach written up first, or gives feedback on a plan that has not yet been authorized for implementation.
---

# Plan

A plan is a document the user reviews before any implementation. Writing one
is the whole task: do not start implementing.

1. Investigate first. Read the code, run inspection commands, and find the
   facts the plan depends on. Do not modify repository files.
2. Resolve decisions that block the plan with `ask_question`. Ask focused
   questions; the user answers in their next message.
3. Save the plan with `create_plan`. Lead with the decision, then the steps in
   order, each naming the files and functions it changes and how it is
   validated. Put open questions and rejected alternatives last.
4. Whenever you save or revise the plan, ask each new or changed open question
   with `ask_question` as well: the plan only records it. Leave a question that
   is already pending on its card. Then end your turn. The plan opens in the
   Plans pane. Remain in plan modification mode until the user authorizes
   implementation.

## Stay with the plan

Follow-up suggestions, corrections, and added requirements for this task revise
the plan; they do not start implementation. Read the current document and use
`update_plan` rather than creating another plan. Research as needed, answer
questions, and keep the document aligned with the discussion. Do not modify
repository files or delegate implementation while planning.

This boundary persists across turns and resumed sessions. Recover the plan and
its authorization from the thread record and conversation; do not infer permission
from an active plan or pending tasks. It applies to the planned task, not unrelated
requests. The user can cancel or replace the plan.

## Begin when asked

A Build click or a clear request to begin implementation ends plan modification
mode. Understand the user's intent in context and in their language; no exact
phrase or button is required. Agreement with the approach and answers to planning
questions are not by themselves permission to start. If intent is unclear, keep
planning and use `ask_question` before implementing.

For example, “use SQLite instead” revises the plan. “Looks good” approves the
approach but does not ask you to act. “Go ahead and build it, using SQLite”
authorizes implementation with that change. “Go” can authorize implementation
when it clearly answers whether to start, but not when it answers whether to
explore another design.

Once authorized, implement the latest agreed plan, incorporating changes in the
authorization. Use `update_plan` to track its tasks; do not create another plan
for progress updates.
