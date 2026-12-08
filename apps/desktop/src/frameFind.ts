import type { FindOptions, FindStatus } from './findInChat';

/** Imperative find controller registered for a mounted `HtmlPreview` iframe. */
export interface FrameFindController {
  search(
    query: string,
    options: FindOptions,
    pattern: RegExp,
    view: { cover: number },
    onStatus: (status: FindStatus) => void,
  ): () => void;
  step(delta: number, view: { cover: number }): void;
  clear(): void;
}

const frames = new WeakMap<HTMLIFrameElement, FrameFindController>();

/** Registers a find controller for a sandboxed `HtmlPreview` iframe. */
export function registerFrameFind(
  frame: HTMLIFrameElement,
  controller: FrameFindController,
): () => void {
  frames.set(frame, controller);
  return () => {
    if (frames.get(frame) === controller) frames.delete(frame);
  };
}

/** Returns the find controller registered for `frame`, if any. */
export function getFrameFind(frame: HTMLIFrameElement): FrameFindController | undefined {
  return frames.get(frame);
}

/** The visible `HtmlPreview` iframe inside `panel`, if any. */
export function visibleFrameIn(panel: Element): HTMLIFrameElement | null {
  for (const frame of panel.querySelectorAll<HTMLIFrameElement>('iframe.html-preview')) {
    if (!frame.closest('[hidden]')) return frame;
  }
  return null;
}
