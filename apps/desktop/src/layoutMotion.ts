import { flushSync } from 'react-dom';

/** As long as a macOS sidebar takes to open, and its ease in and out. */
const DURATION = 260;
const ease = (t: number) => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2);

const PANES = ['.sidebar', '.document-pane'] as const;

/** Ends the movement under way, leaving the window as its change has it. */
let settle: (() => void) | undefined;

const tracks = (app: HTMLElement) =>
  getComputedStyle(app).gridTemplateColumns.split(' ').map(parseFloat);

type Move = (progress: number) => void;

/** Ends any pane slide under way, leaving the window laid out by its current rules. */
export function settleLayoutMotion() {
  settle?.();
}

/** Runs `steps` from 0 to 1 over the movement's time, then `undo`. */
function run(steps: Move[], undo: (() => void)[]) {
  if (!steps.length) {
    for (const restore of undo) restore();
    return;
  }
  const started = performance.now();
  let frame = 0;
  let done = false;
  const finish = () => settle?.();
  const step = (now: number) => {
    if (done) return;
    const progress = Math.min((now - started) / DURATION, 1);
    for (const move of steps) move(ease(progress));
    if (progress < 1) frame = requestAnimationFrame(step);
    else settle?.();
  };
  settle = () => {
    if (done) return;
    done = true;
    window.removeEventListener('resize', finish);
    cancelAnimationFrame(frame);
    for (const restore of undo) restore();
    settle = undefined;
  };
  window.addEventListener('resize', finish);
  step(started);
}

/**
 * Makes a change of the window's layout, a sidebar shown or hidden, the way a macOS window
 * does: nothing is scaled. The pane slides in from its edge at its own width while the
 * conversation takes up or gives the room, laid out anew at each step. With reduced motion,
 * driven by a test, or where the window is not laid out, the change is at once. Moving the
 * pane between a sidebar and the chat's place is no movement: it is simply there.
 */
export function moving(change: () => void) {
  const app = document.querySelector<HTMLElement>('.app');
  if (
    !app ||
    navigator.webdriver ||
    typeof window.matchMedia !== 'function' ||
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  ) {
    change();
    return;
  }
  settle?.();
  const from = tracks(app);
  const before = PANES.map((pane) =>
    app.querySelector(`:scope > ${pane}`)?.getBoundingClientRect(),
  );
  const place = app.dataset.pane;
  flushSync(change);
  // The pane went between the chat's place and a sidebar, as the workspace shortcut takes
  // tabs out of the chat's place: it is simply there.
  if (app.dataset.pane !== place) return;
  const to = tracks(app);
  const panes = PANES.map((pane) => app.querySelector<HTMLElement>(`:scope > ${pane}`));
  const after = panes.map((pane) => pane?.getBoundingClientRect());
  if (from.length !== to.length || [...from, ...to].some(Number.isNaN)) return;
  // A pane that comes or goes without a column of its own, as over the chat, has no edge to
  // slide from.
  if (!from.some((width, index) => Math.abs(width - to[index]) >= 1)) return;

  const steps: Move[] = [];
  const undo: (() => void)[] = [];
  const middle = app.getBoundingClientRect().left + app.clientWidth / 2;
  panes.forEach((pane, index) => {
    const was = before[index];
    const is = after[index];
    if (!pane || !was || !is || was.width < 1 === is.width < 1) return;
    // Shown or hidden: the pane keeps its width against the conversation's edge of its
    // column, so the rest of it is past the window's edge until the column has grown.
    const shown = was.width < 1 ? is : was;
    pane.style.width = `${shown.width}px`;
    pane.style.justifySelf = shown.left + shown.width / 2 < middle ? 'end' : 'start';
    pane.dataset.sliding = '';
    undo.push(() => {
      pane.style.width = '';
      pane.style.justifySelf = '';
      delete pane.dataset.sliding;
    });
  });
  // The columns go from the widths they had to the widths they have. React keeps the
  // window's own columns in its inline style, so these stand over them in a rule.
  const rule = document.createElement('style');
  document.head.append(rule);
  steps.push((progress) => {
    const columns = from.map((width, index) => width + (to[index] - width) * progress);
    rule.textContent = `.app { grid-template-columns: ${columns.map((width) => `${width}px`).join(' ')} !important; }`;
  });
  undo.push(() => rule.remove());
  run(steps, undo);
}
