import type { Thread } from './types';

/**
 * The rendered row holding transcript item `id`: its message, the question row
 * showing it as an answer, or the span or peer row grouping it.
 */
export function transcriptItemElement(scroller: HTMLElement, id: string): HTMLElement | null {
  return (
    scroller.querySelector<HTMLElement>(`[data-item-id="${CSS.escape(id)}"]`) ??
    scroller.querySelector<HTMLElement>(`[data-answer-ids~="${CSS.escape(id)}"]`) ??
    [...scroller.querySelectorAll<HTMLElement>('[data-scroll-items]')].find((block) =>
      block.dataset.scrollItems!.split(' ').includes(id),
    ) ??
    null
  );
}

const REVEAL_MS = 2400;

/**
 * Shows transcript item `id` for a search match: opens the disclosures that
 * hide it, scrolls it to the middle of `scroller`, and highlights it briefly.
 * An item inside a folded span, a call or any other row, renders only once
 * the span opens, so it is found when it appears; until then the span is
 * highlighted. Returns a cleanup that stops waiting and clears the highlight
 * timer.
 */
export function revealTranscriptItem(
  scroller: HTMLElement,
  id: string,
  needId?: string,
): () => void {
  const row = transcriptItemElement(scroller, id);
  if (!row) return () => undefined;
  let timer = 0;
  let marked: HTMLElement | undefined;
  const highlight = (element: HTMLElement) => {
    marked?.classList.remove('search-revealed');
    window.clearTimeout(timer);
    marked = element;
    element.classList.add('search-revealed');
    timer = window.setTimeout(() => element.classList.remove('search-revealed'), REVEAL_MS);
  };
  // A span takes its first item's ID, so only a row that groups no items is
  // the match itself.
  if (row.dataset.scrollItems === undefined) {
    const need = needId
      ? row.querySelector<HTMLElement>(`[data-need-id="${CSS.escape(needId)}"]`)
      : null;
    if (need) need.scrollIntoView({ block: 'center' });
    highlight(need ?? row);
    // A decision still open where it was asked takes the keyboard, as its card does elsewhere.
    row
      .querySelector<HTMLElement>('.question-card :is(.question-option, textarea)')
      ?.focus({ preventScroll: true });
    return () => window.clearTimeout(timer);
  }
  const shown = () =>
    row.querySelector<HTMLElement>(`[data-call-id="${CSS.escape(id)}"]`) ??
    transcriptItemElement(row, id) ??
    (row.matches('.peer-reply.folded') ? row : null);
  const show = (target: HTMLElement) => {
    for (let element: HTMLElement | null = target; element && element !== row;) {
      if (element instanceof HTMLDetailsElement) element.open = true;
      element = element.parentElement;
    }
    // Command, pull request, and folded peer-reply rows keep their body behind a toggle.
    target
      .querySelector<HTMLButtonElement>(
        ':scope > [aria-expanded="false"], :scope > .pr-tool-header > [aria-expanded="false"], :scope > .peer-reply-header > .peer-reply-toggle[aria-expanded="false"]',
      )
      ?.click();
    target.scrollIntoView({ block: 'center' });
    highlight(target);
  };
  if (row instanceof HTMLDetailsElement) row.open = true;
  const target = shown();
  if (target) {
    show(target);
    return () => window.clearTimeout(timer);
  }
  highlight(row);
  const observer = new MutationObserver(() => {
    const target = shown();
    if (!target) return;
    observer.disconnect();
    show(target);
  });
  observer.observe(row, { childList: true, subtree: true });
  return () => {
    observer.disconnect();
    window.clearTimeout(timer);
  };
}

export function readTranscriptAnchor(viewport: HTMLElement, content: HTMLElement) {
  const top = viewport.getBoundingClientRect().top;
  const row = Array.from(content.children).find(
    (element) =>
      element.hasAttribute('data-item-id') && element.getBoundingClientRect().bottom > top,
  ) as HTMLElement | undefined;
  const id = row?.dataset.anchorId ?? row?.dataset.itemId;
  if (!row || !id) return null;
  return { id, offset: row.getBoundingClientRect().top - top };
}

export function transcriptAnchorPosition(
  viewport: HTMLElement,
  content: HTMLElement,
  anchor: NonNullable<Thread['scrollAnchor']>,
) {
  const row = Array.from(content.children).find((element) => {
    const { itemId, scrollItems, answerIds } = (element as HTMLElement).dataset;
    return (
      itemId === anchor.id ||
      scrollItems?.split(' ').includes(anchor.id) ||
      answerIds?.split(' ').includes(anchor.id)
    );
  });
  return row
    ? viewport.scrollTop +
        row.getBoundingClientRect().top -
        viewport.getBoundingClientRect().top -
        anchor.offset
    : null;
}

export function captureTranscriptAnchor(viewport: HTMLElement, content: HTMLElement) {
  const top = viewport.getBoundingClientRect().top;
  const anchors = Array.from(content.children)
    .filter((element) => !element.hasAttribute('data-transcript-history'))
    .map((element) => ({ element, top: element.getBoundingClientRect().top }))
    .filter((anchor) => anchor.element.getBoundingClientRect().bottom > top);
  const height = content.getBoundingClientRect().height;
  const position = viewport.scrollTop;
  return () => {
    const anchor = anchors.find(({ element }) => element.isConnected);
    viewport.scrollTop = anchor
      ? viewport.scrollTop + anchor.element.getBoundingClientRect().top - anchor.top
      : position + content.getBoundingClientRect().height - height;
  };
}

/**
 * Scrolls `scroller` to item `id`, moves focus to it, and highlights it
 * briefly. Returns false when the item is not rendered, such as on an older
 * page.
 */
export function showTranscriptItemIn(scroller: HTMLElement | null, id: string): boolean {
  const row = scroller && transcriptItemElement(scroller, id);
  if (!scroller || !row) return false;
  row.scrollIntoView({ block: 'center' });
  row.focus({ preventScroll: true });
  revealTranscriptItem(scroller, id);
  return true;
}

/**
 * Scrolls the conversation that holds `from` to item `id`, moves focus to it
 * and highlights it briefly: an answer's link to its question and back.
 * Returns false when the item is not rendered, such as on an older page.
 */
export function showTranscriptItem(from: Element, id: string): boolean {
  return showTranscriptItemIn(from.closest<HTMLElement>('.messages'), id);
}
