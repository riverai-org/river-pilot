let users = 0;
let timer: ReturnType<typeof setInterval> | undefined;

export function animateThreadSpinners() {
  const paint = () => {
    const offset = String(-((performance.now() % 1150) / 1150) * 100);
    for (const arc of document.querySelectorAll('.thread-indicator.running .thread-spinner-arc')) {
      arc.setAttribute('stroke-dashoffset', offset);
    }
  };
  if (users++ === 0) {
    paint();
    timer = setInterval(paint, 1000 / 30);
  }
  return () => {
    if (--users === 0) {
      clearInterval(timer);
      timer = undefined;
    }
  };
}

/**
 * The spinners the stylesheet marks as turning: the tool chip's, and a task
 * under way in a message's task list or the plan card. One clock turns them
 * all, as it does the sidebar's, so a spinner drawn again mid-turn carries on
 * where it was instead of starting over.
 */
const SPINNERS = [
  '.running-spinner',
  ".task-list-item[data-state='in_progress'] > .task-mark",
  ".task-list-item[data-state='in_progress'] > p:first-child > .task-mark",
  '[data-live-tasks] .task-list-item[data-next] > .task-mark',
  '[data-live-tasks] .task-list-item[data-next] > p:first-child > .task-mark',
  "li[data-state='in_progress'] > .plan-task-mark",
].join(', ');

/** How long one turn of these spinners takes, in milliseconds. */
const SPIN_MS = 800;

/** Turns every spinner in `SPINNERS` by the clock, for the life of the window. */
export function turnSpinners() {
  const still = window.matchMedia('(prefers-reduced-motion: reduce)');
  setInterval(() => {
    if (still.matches || document.hidden) return;
    const angle = `rotate(${Math.round(((performance.now() % SPIN_MS) / SPIN_MS) * 360)}deg)`;
    for (const spinner of document.querySelectorAll<HTMLElement>(SPINNERS))
      spinner.style.transform = angle;
  }, 1000 / 30);
}
