import { sidebarDrop, splitDrop } from './sidebarDrop';

interface Drop {
  to: number;
  warp: string | null;
  before: string | null;
  /** The root thread shown right above the drop in the same group, if any. */
  after: string | null;
  /** The next root thread shown below the drop, in any group. */
  ahead: string | null;
}

export function dragSidebar({
  event,
  source,
  kind,
  pinnedWarp,
  lifted,
  drop,
  split,
  thread,
  prepare,
  fail,
}: {
  event: PointerEvent;
  source: HTMLElement;
  kind: 'thread' | 'warp';
  pinnedWarp?: string;
  lifted(active: boolean): void;
  /**
   * Moves the dragged item to `target`. `ended` aborts when the drag ends,
   * however it ends (settled, timed out, disposed, or replaced by another
   * drag): a drop that waits for something before it sends must not send
   * once the drag has ended.
   */
  drop(target: Drop, ended: AbortSignal): Promise<unknown>;
  /** Opens the dragged thread side by side with the thread it was dropped on. */
  split?(target: string): void;
  /**
   * The thread being dragged, when `source` is not its own row: a pill of
   * a split's row. `prepare` runs as the drag starts and must render that
   * thread's own row (by ending the split), which the drag then moves.
   */
  thread?: string;
  prepare?(): void;
  fail(error: unknown): void;
}): { active(): boolean; cancel(): void; dispose(): void } {
  let list = source.closest<HTMLElement>('.thread-list')!;
  const nav = list.closest('nav')!;
  let sourceWarp =
    kind === 'thread' ? (source.closest<HTMLElement>('.warp')?.dataset.warp ?? null) : null;
  const sourceBox = source.getBoundingClientRect();
  const pointer = event.pointerId;
  const startY = event.clientY;
  let display = list.style.display;
  const scrollStart = nav.scrollTop;
  const focus = document.activeElement as HTMLElement | null;
  const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const motion = { duration: 180, easing: 'cubic-bezier(.22,.8,.25,1)' };
  const canAnimate = () => !reduced && !document.hidden;
  const navBounds = nav.getBoundingClientRect();
  let y = startY;
  let frame = 0;
  let phase: 'pressed' | 'dragging' | 'settling' | 'done' = 'pressed';
  /** Aborted as the drag ends; see `drop`. */
  const ended = new AbortController();
  let preview: HTMLElement;
  let gap: HTMLElement;
  let ghost: HTMLElement;
  let home: HTMLElement;
  let next: ChildNode | null;
  let homeNext: ChildNode | null;
  let emptySource: HTMLElement | null;
  let scrollAtMeasure = scrollStart;
  let bounds: { element: HTMLElement; top: number; bottom: number; warp: string | null }[] = [];
  let groups: typeof bounds = [];
  let splitRows: { element: HTMLElement; top: number; bottom: number; thread: string }[] = [];
  let splitTarget: (typeof splitRows)[number] | null = null;
  let gapBounds = sourceBox;
  const animations = new Map<HTMLElement, Animation>();
  const rows = () =>
    [...preview.querySelectorAll<HTMLElement>('.thread-family[data-depth="0"]')].filter(
      (row) => row !== gap && !gap.contains(row),
    );
  const blocks = () =>
    [...preview.children].filter(
      (element): element is HTMLElement =>
        element instanceof HTMLElement &&
        element !== gap &&
        !!element.querySelector('[data-thread]'),
    );
  const animated = () =>
    [...preview.querySelectorAll<HTMLElement>('.warp, .thread-family[data-depth="0"]')].filter(
      (element) => element !== gap && !gap.contains(element) && element.getClientRects().length > 0,
    );
  const measure = () => {
    const box = (element: HTMLElement) => {
      const group = element.parentElement?.closest<HTMLElement>('.warp');
      const hidden = group?.dataset.collapsed === 'true' && !element.getClientRects().length;
      const rect = hidden
        ? group.querySelector('.warp-header')!.getBoundingClientRect()
        : element.getBoundingClientRect();
      return {
        element,
        top: hidden ? rect.bottom : rect.top,
        bottom: rect.bottom,
        warp: element.closest<HTMLElement>('.warp')?.dataset.warp ?? null,
      };
    };
    bounds = (kind === 'thread' ? rows() : blocks()).map(box);
    groups = [...preview.querySelectorAll<HTMLElement>('.warp')]
      .filter((group) => group !== gap)
      .map(box);
    splitRows = split
      ? [...preview.querySelectorAll<HTMLElement>('.thread-row[data-thread]')]
          .filter((row) => !gap.contains(row) && row.getClientRects().length > 0)
          .map((element) => {
            const rect = element.getBoundingClientRect();
            return {
              element,
              top: rect.top,
              bottom: rect.bottom,
              thread: element.dataset.thread!,
            };
          })
      : [];
    gapBounds = gap.getBoundingClientRect();
    scrollAtMeasure = nav.scrollTop;
  };
  const hover = (target: typeof splitTarget) => {
    if (target?.element === splitTarget?.element) return;
    splitTarget?.element.classList.remove('split-target');
    splitTarget = target;
    target?.element.classList.add('split-target');
    ghost.classList.toggle('splitting', !!target);
  };
  const project = (parent: HTMLElement, before: ChildNode | null, restore = false) => {
    if (!restore && gap.parentElement === parent && gap.nextSibling === before) return;
    const previous = new Map(
      animated().map((element) => [element, element.getBoundingClientRect()]),
    );
    const frames = new Map(
      [...preview.querySelectorAll<HTMLElement>('.sidebar-warp-frame')].map((element) => [
        element,
        element.getBoundingClientRect().height,
      ]),
    );
    for (const animation of animations.values()) animation.cancel();
    animations.clear();
    parent.insertBefore(gap, before);
    if (restore && home !== preview)
      preview.insertBefore(home, homeNext?.parentNode === preview ? homeNext : null);
    if (
      emptySource &&
      gap.parentElement !== emptySource &&
      !rows().some((row) => row.parentElement === emptySource)
    ) {
      emptySource.remove();
    }
    for (const group of preview.querySelectorAll('.warp')) {
      group.classList.toggle('drop-target', kind === 'thread' && group === gap.parentElement);
    }
    const elements = animated();
    const final = new Map(elements.map((element) => [element, element.getBoundingClientRect()]));
    measure();
    if (!canAnimate()) return;
    for (const [element, height] of frames) {
      if (!element.isConnected) continue;
      const target = element.parentElement!.getBoundingClientRect().height;
      if (Math.abs(target - height) < 0.5) continue;
      animations.set(
        element,
        element.animate([{ height: `${height}px` }, { height: `${target}px` }], motion),
      );
    }
    const delta = (element: HTMLElement) =>
      (previous.get(element)?.top ?? final.get(element)!.top) - final.get(element)!.top;
    for (const element of elements) {
      const parent = element.parentElement?.closest<HTMLElement>('.warp');
      const shift = delta(element) - (parent && final.has(parent) ? delta(parent) : 0);
      if (Math.abs(shift) < 0.5) continue;
      const animation = element.animate(
        [{ transform: `translateY(${shift}px)` }, { transform: 'translateY(0)' }],
        motion,
      );
      animations.set(element, animation);
      animation.onfinish = () => {
        if (animations.get(element) === animation) animations.delete(element);
      };
    }
  };
  const projectPointer = () => {
    const localY = y + nav.scrollTop - scrollAtMeasure;
    if (kind === 'thread' && split) {
      const thread = splitDrop(localY, splitRows);
      hover(splitRows.find((row) => row.thread === thread) ?? null);
      if (thread) return;
    }
    if (localY >= gapBounds.top && localY <= gapBounds.bottom) return;
    if (kind === 'warp') {
      const to = bounds.filter((block) => localY > (block.top + block.bottom) / 2).length;
      project(preview, bounds[to]?.element ?? null);
      return;
    }
    const target = sidebarDrop(localY, sourceWarp, bounds, groups, pinnedWarp);
    const group = target.warp
      ? groups.find((candidate) => candidate.warp === target.warp)?.element
      : undefined;
    if (target.warp && group) {
      const before =
        bounds.slice(target.to).find((row) => row.warp === target.warp)?.element ?? null;
      project(group, before);
    } else {
      const before = bounds[target.to]?.element;
      project(preview, before?.closest<HTMLElement>('.warp') ?? before ?? null);
    }
  };
  const paint = () => {
    if (phase !== 'dragging') return;
    if (!list.isConnected || !source.isConnected) {
      cleanup();
      return;
    }
    const scroll = nav.scrollTop;
    if (y < navBounds.top + 32) nav.scrollBy(0, -Math.min(12, (navBounds.top + 32 - y) / 3));
    else if (y > navBounds.bottom - 32)
      nav.scrollBy(0, Math.min(12, (y - navBounds.bottom + 32) / 3));
    ghost.style.transform = `translateY(${y - startY}px)`;
    projectPointer();
    if (nav.scrollTop !== scroll) frame = requestAnimationFrame(paint);
  };
  const start = () => {
    if (prepare && thread) {
      prepare();
      const row = nav.querySelector<HTMLElement>(
        `.thread-row[data-thread="${CSS.escape(thread)}"]:not(.split-pair):not(.split-away)`,
      );
      if (!row) {
        cleanup();
        return;
      }
      source = row.closest<HTMLElement>('.thread-family')!;
      list = source.closest<HTMLElement>('.thread-list')!;
      display = list.style.display;
      sourceWarp = source.closest<HTMLElement>('.warp')?.dataset.warp ?? null;
    }
    phase = 'dragging';
    lifted(true);
    document.body.classList.add('sorting');
    preview = list.cloneNode(true) as HTMLElement;
    preview.classList.add('sidebar-preview');
    preview.setAttribute('aria-hidden', 'true');
    preview.inert = true;
    const identity =
      kind === 'warp'
        ? source.dataset.warp!
        : source.querySelector<HTMLElement>('[data-thread]')!.dataset.thread!;
    gap =
      kind === 'warp'
        ? preview.querySelector<HTMLElement>(`[data-warp="${CSS.escape(identity)}"]`)!
        : preview
            .querySelector<HTMLElement>(`[data-thread="${CSS.escape(identity)}"]`)!
            .closest<HTMLElement>('.thread-family')!;
    home = gap.parentElement!;
    next = gap.nextSibling;
    homeNext = home.nextSibling;
    emptySource = kind === 'thread' ? gap.closest<HTMLElement>('.warp') : null;
    ghost = source.cloneNode(true) as HTMLElement;
    ghost.classList.add('sidebar-drag-ghost');
    ghost.setAttribute('aria-hidden', 'true');
    ghost.inert = true;
    Object.assign(ghost.style, {
      position: 'fixed',
      top: `${sourceBox.top}px`,
      left: `${sourceBox.left}px`,
      width: `${sourceBox.width}px`,
      margin: '0',
    });
    ghost.style.setProperty('--warp', getComputedStyle(source).getPropertyValue('--warp'));
    gap.classList.add('sidebar-drop-gap');
    for (const group of preview.querySelectorAll('.warp')) {
      if (group === gap) continue;
      const frame = document.createElement('div');
      frame.className = 'sidebar-warp-frame';
      group.prepend(frame);
    }
    list.before(preview);
    list.style.display = 'none';
    document.body.append(ghost);
    nav.scrollTop = scrollStart;
    measure();
    paint();
  };
  const move = (next: PointerEvent) => {
    if (next.pointerId !== pointer || phase === 'settling' || phase === 'done') return;
    y = next.clientY;
    if (phase === 'pressed' && Math.abs(y - startY) >= 4) start();
    else if (phase === 'dragging') {
      cancelAnimationFrame(frame);
      paint();
    }
  };
  const cleanup = (restoreFocus = true) => {
    if (phase === 'done') return;
    phase = 'done';
    ended.abort();
    cancelAnimationFrame(frame);
    window.removeEventListener('pointermove', move);
    window.removeEventListener('pointerup', up);
    window.removeEventListener('pointercancel', cancelPointer);
    window.removeEventListener('blur', cancel);
    window.removeEventListener('resize', cancel);
    window.removeEventListener('keydown', key);
    for (const animation of animations.values()) animation.cancel();
    preview?.remove();
    ghost?.remove();
    list.style.display = display;
    document.body.classList.remove('sorting');
    if (restoreFocus) focus?.focus({ preventScroll: true });
    setTimeout(() => lifted(false), 0);
  };
  const finish = async (commit: boolean) => {
    if (phase === 'done' || phase === 'settling') return;
    if (phase === 'pressed') {
      cleanup();
      return;
    }
    projectPointer();
    phase = 'settling';
    cancelAnimationFrame(frame);
    if (commit && splitTarget && split) {
      await openSplit(splitTarget.thread);
      return;
    }
    hover(null);
    if (!commit) project(home, next?.parentNode === home ? next : null, true);
    const target = {
      left: gapBounds.left,
      top: gapBounds.top + scrollAtMeasure - nav.scrollTop,
      width: gapBounds.width,
    };
    const animation = canAnimate()
      ? ghost.animate(
          [
            { transform: `translateY(${y - startY}px)`, width: `${sourceBox.width}px` },
            {
              transform: `translate(${target.left - sourceBox.left}px, ${target.top - sourceBox.top}px)`,
              width: `${target.width}px`,
            },
          ],
          { ...motion, fill: 'forwards' },
        )
      : undefined;
    if (!animation)
      Object.assign(ghost.style, {
        transform: `translate(${target.left - sourceBox.left}px, ${target.top - sourceBox.top}px)`,
        width: `${target.width}px`,
      });
    let settleTimer: ReturnType<typeof setTimeout> | undefined;
    const settled = animation
      ? new Promise<void>((resolve) => {
          animation.onfinish = () => resolve();
          animation.oncancel = () => resolve();
          settleTimer = setTimeout(resolve, motion.duration + 50);
        })
      : Promise.resolve();
    const siblings = [...preview.children];
    const nextBlock = siblings
      .slice(siblings.indexOf(gap) + 1)
      .find((element) => element.querySelector('[data-thread]'));
    const families = [...preview.querySelectorAll<HTMLElement>('.thread-family[data-depth="0"]')];
    const to = families.indexOf(gap);
    const threadOf = (element: Element | null | undefined) =>
      element?.querySelector<HTMLElement>('[data-thread]')?.dataset.thread ?? null;
    const above = gap.previousElementSibling;
    const position: Drop = {
      to,
      warp: gap.closest<HTMLElement>('.warp')?.dataset.warp ?? null,
      before: threadOf(nextBlock),
      after: above?.matches('.thread-family[data-depth="0"]') ? threadOf(above) : null,
      ahead: threadOf(families[to + 1]),
    };
    let timeout: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        Promise.all([settled, commit ? drop(position, ended.signal) : Promise.resolve()]),
        new Promise<never>((_resolve, reject) => {
          timeout = setTimeout(
            () => reject(new Error('Moving the sidebar item timed out after 10 seconds.')),
            10000,
          );
        }),
      ]);
    } catch (error) {
      if (ghost.isConnected) fail(error);
    } finally {
      clearTimeout(timeout);
      clearTimeout(settleTimer);
      animation?.cancel();
      cleanup();
    }
  };
  /**
   * Opens the split on this frame; the list settles back to its order while
   * the ghost fades out over the row it was dropped on.
   */
  const openSplit = async (thread: string) => {
    try {
      split!(thread);
    } catch (error) {
      fail(error);
    }
    project(home, next?.parentNode === home ? next : null, true);
    const animation = canAnimate()
      ? ghost.animate([{ opacity: 1 }, { opacity: 0 }], { ...motion, fill: 'forwards' })
      : undefined;
    if (animation)
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, motion.duration + 50);
        animation.onfinish = animation.oncancel = () => {
          clearTimeout(timer);
          resolve();
        };
      });
    animation?.cancel();
    // The opened pane took the keyboard focus; the element focused before
    // the drag may sit in the other pane now and would move the focus back.
    cleanup(false);
  };
  const up = (next: PointerEvent) => {
    if (next.pointerId === pointer) {
      y = next.clientY;
      void finish(true);
    }
  };
  const cancelPointer = (next: PointerEvent) => {
    if (next.pointerId === pointer) void finish(false);
  };
  const cancel = () => {
    void finish(false);
  };
  const key = (next: KeyboardEvent) => {
    if (next.key === 'Escape') {
      next.preventDefault();
      cancel();
    }
  };
  window.addEventListener('pointermove', move);
  window.addEventListener('pointerup', up);
  window.addEventListener('pointercancel', cancelPointer);
  window.addEventListener('blur', cancel);
  window.addEventListener('resize', cancel);
  window.addEventListener('keydown', key);
  return { active: () => phase !== 'done', cancel, dispose: cleanup };
}
