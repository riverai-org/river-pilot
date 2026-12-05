/**
 * The click handlers of the plan actions offered in more than one place.
 * Each reports its button (`usage.ts`) beside the action the place passes
 * in, so one action has one name wherever it is clicked.
 */

/** Opens a plan: a row of the plans list, the composer's plan strip, or View plan in the transcript. */
export function openPlanClicked(open: () => void) {
  open();
}

/**
 * Opens the thread that owns a plan, from a plans list row's menu. Owned by on the
 * plan itself is a button of its own, `thread_open_parent`.
 */
export function openPlanOwnerClicked(open: () => void) {
  open();
}

/** Builds a plan: Build on the plan, or in its tab's menu. */
export function buildPlanClicked(build: () => void) {
  build();
}

/** Marks a plan completed, or reopens it: in the plan tab's menu. */
export function completePlanClicked(toggle: () => void) {
  toggle();
}

/** Moves a plan to Trash: from a plans list row's menu, or the plan tab's. */
export function trashPlanClicked(trash: () => void) {
  trash();
}
