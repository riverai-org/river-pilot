import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { fileArgs } from './hosts';
import type { FileMatch } from './fileSearch';
import { messageOf } from './userMessage';
import { workspacePath } from './workspace';
import type { Artifact, Item, PlanTask, Thread } from './types';

/** Where a plan stands: the step in hand, of how many, and the one after it. */
export interface PlanProgress {
  /** The step being worked on; with none in hand, how many are done. */
  step: number;
  total: number;
  current?: PlanTask;
  next?: PlanTask;
}

/** Progress through a plan's tasks. Cancelled tasks are not steps. */
export function planProgress(tasks: readonly PlanTask[]): PlanProgress | undefined {
  const steps = tasks.filter((task) => task.status !== 'cancelled');
  if (!steps.length) return;
  const done = steps.filter((task) => task.status === 'completed').length;
  const current = steps.find((task) => task.status === 'in_progress');
  return {
    step: current ? done + 1 : done,
    total: steps.length,
    current,
    next: steps.find((task) => task.status === 'pending'),
  };
}

/** The plan a thread is working through: its newest that is neither finished nor trashed. */
export function activePlan(artifacts: readonly Artifact[] | undefined): Artifact | undefined {
  return artifacts
    ?.filter((plan) => plan.kind === 'plan' && !plan.trashed && plan.state !== 'completed')
    .reduce<Artifact | undefined>(
      (latest, plan) => (latest && latest.at >= plan.at ? latest : plan),
      undefined,
    );
}

/** The text of the newest message the user typed, among items oldest first. */
export function lastSentText(items: readonly Item[]): string | undefined {
  return items.findLast(
    (item) => item.kind === 'user' && !!item.text.trim() && messageOf(item).type === 'text',
  )?.text;
}

/**
 * A workspace file as a message names it: its path in inline code, which a
 * sent message shows as a link that opens the file.
 */
export function fileToken(path: string): string {
  return `\`${path}\``;
}

const MIRROR_STYLES = [
  'boxSizing',
  'paddingTop',
  'paddingRight',
  'paddingBottom',
  'paddingLeft',
  'borderTopWidth',
  'borderRightWidth',
  'borderBottomWidth',
  'borderLeftWidth',
  'borderTopStyle',
  'borderRightStyle',
  'borderBottomStyle',
  'borderLeftStyle',
  'fontFamily',
  'fontSize',
  'fontStyle',
  'fontWeight',
  'fontVariant',
  'letterSpacing',
  'lineHeight',
  'tabSize',
  'textIndent',
  'textTransform',
  'wordBreak',
  'overflowWrap',
  'whiteSpace',
  'direction',
] as const;

/**
 * Fits `element`'s height to its text without letting its parent collapse
 * during measurement. When laid out in a browser, measures in an off-flow
 * mirror so the live box never collapses and fractional WebView zoom rounding
 * is absorbed; falls back to locking the parent's height and preserving
 * `element.scrollTop` when `clientWidth` is unavailable (e.g. jsdom).
 */
export function fitTextHeight(
  element: HTMLTextAreaElement,
  extra = 0,
  measureHeight: 'auto' | '0' = 'auto',
): void {
  const doc = element.ownerDocument;
  if (!doc.body || element.clientWidth <= 0) {
    const parent = element.parentElement;
    const held = parent?.style.minHeight;
    const scrollTop = element.scrollTop;
    const lock = parent ? parent.getBoundingClientRect().height : 0;
    if (parent && lock > 0) parent.style.minHeight = `${lock}px`;
    element.style.height = measureHeight;
    element.style.height = `${element.scrollHeight + extra}px`;
    if (element.scrollTop !== scrollTop) element.scrollTop = scrollTop;
    if (parent && lock > 0) parent.style.minHeight = held ?? '';
    return;
  }
  const style = getComputedStyle(element);
  const mirror = doc.createElement('textarea');
  mirror.setAttribute('aria-hidden', 'true');
  mirror.tabIndex = -1;
  mirror.readOnly = true;
  mirror.rows = element.rows;
  mirror.value = element.value;
  mirror.placeholder = element.placeholder;
  mirror.style.position = 'fixed';
  mirror.style.top = '-9999px';
  mirror.style.left = '-9999px';
  mirror.style.visibility = 'hidden';
  mirror.style.pointerEvents = 'none';
  mirror.style.overflow = 'hidden';
  mirror.style.resize = 'none';
  mirror.style.contain = 'layout style';
  for (const property of MIRROR_STYLES) mirror.style[property] = style[property];
  const bordersX =
    (parseFloat(style.borderLeftWidth) || 0) + (parseFloat(style.borderRightWidth) || 0);
  const bordersY =
    style.boxSizing === 'border-box'
      ? (parseFloat(style.borderTopWidth) || 0) + (parseFloat(style.borderBottomWidth) || 0)
      : 0;
  const paddingsX = (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0);
  const paddingsY =
    style.boxSizing === 'border-box'
      ? 0
      : (parseFloat(style.paddingTop) || 0) + (parseFloat(style.paddingBottom) || 0);
  // The box is measured as it is laid out. A transform on it changes how wide it is drawn, not
  // where its text wraps, so a box drawn narrower or wider than its layout is taken at its
  // layout width; otherwise the rectangle's own width keeps the fraction a zoomed window gives.
  const drawnWidth = element.getBoundingClientRect().width;
  const rectWidth =
    element.offsetWidth > 0 && Math.abs(drawnWidth - element.offsetWidth) > 1
      ? element.offsetWidth
      : drawnWidth;
  const scrollbarGutter = Math.max(
    0,
    element.offsetWidth - element.clientWidth - Math.round(bordersX),
  );
  const innerWidth =
    rectWidth > 0 ? Math.max(0, rectWidth - bordersX - scrollbarGutter) : element.clientWidth;
  mirror.style.width =
    style.boxSizing === 'border-box'
      ? `${innerWidth + bordersX}px`
      : `${Math.max(0, innerWidth - paddingsX)}px`;
  mirror.style.height = measureHeight;
  mirror.style.minHeight = measureHeight === '0' ? '0' : style.minHeight;
  mirror.style.maxHeight = 'none';
  doc.body.append(mirror);
  let target: number;
  try {
    target = Math.max(0, mirror.scrollHeight + (extra || bordersY) - paddingsY);
    // At fractional WebView zoom, CSS-pixel rounding of scrollHeight can leave a
    // 1px overflow when applied back as height; absorb that on the off-flow mirror.
    for (let step = 0; step < 3; step++) {
      mirror.style.height = `${target}px`;
      const rounding = mirror.scrollHeight - mirror.clientHeight;
      if (rounding <= 0 || rounding > 2) break;
      target += rounding;
    }
  } finally {
    mirror.remove();
  }
  const next = `${target}px`;
  if (element.style.height !== next) element.style.height = next;
}

function observeTextWidth(element: HTMLTextAreaElement): () => void {
  let width = element.clientWidth;
  let frame = 0;
  const observer = new ResizeObserver(() => {
    if (element.clientWidth === width) return;
    width = element.clientWidth;
    // Resizing the observed box inside its own callback triggers a ResizeObserver loop error.
    window.cancelAnimationFrame(frame);
    frame = window.requestAnimationFrame(() => fitTextHeight(element));
  });
  observer.observe(element);
  return () => {
    window.cancelAnimationFrame(frame);
    observer.disconnect();
  };
}

/**
 * Keeps `ref`'s textarea sized to `text` and `fontSize`, refitting on width
 * changes without recreating its `ResizeObserver` on every keystroke.
 */
export function useGrowWithText(
  ref: RefObject<HTMLTextAreaElement | null>,
  text: string,
  fontSize?: number,
): void {
  const previous = useRef<{ text: string; fontSize?: number } | undefined>(undefined);
  useLayoutEffect(() => {
    if (ref.current) return observeTextWidth(ref.current);
  }, [ref]);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    const prev = previous.current;
    previous.current = { text, fontSize };
    // Ordinary typing at the end can never shrink the box: if the text still fits
    // within the current fitted height, skip the auto-height collapse/reflow cycle.
    if (
      prev &&
      prev.text.length > 0 &&
      prev.fontSize === fontSize &&
      text.length > prev.text.length &&
      text.startsWith(prev.text) &&
      element.style.height &&
      element.clientHeight > 0 &&
      element.scrollHeight <= element.clientHeight
    )
      return;
    fitTextHeight(element);
  }, [ref, text, fontSize]);
}

const noFiles: FileMatch[] = [];

/**
 * Workspace files matching `query`, best first; `undefined` asks for nothing.
 * The file list loads on the first query and the search runs off the main
 * thread, so typing never waits for either. A list that cannot be read is
 * reported and completes no files.
 */
export function useFileMatches(
  thread: Pick<Thread, 'cwd' | 'remote' | 'host'>,
  query: string | undefined,
  fail: (error: unknown) => void,
  limit = 5,
): FileMatch[] {
  const cwd = workspacePath(thread);
  const host = fileArgs(cwd, thread).host;
  const wanted = query !== undefined;
  const [listed, setListed] = useState<{ key: string; paths: string[] }>();
  const [matches, setMatches] = useState<{ query: string; results: FileMatch[] }>();
  const worker = useRef<Worker>(null);
  const key = JSON.stringify([cwd, host]);
  const paths = listed?.key === key ? listed.paths : undefined;
  const loaded = paths !== undefined;
  useEffect(() => {
    if (!wanted || loaded) return;
    let current = true;
    invoke<string[]>('list_workspace_files', host ? { cwd, host } : { cwd }).then(
      (paths) => {
        if (current) setListed({ key, paths });
      },
      (error: unknown) => {
        if (!current) return;
        setListed({ key, paths: [] });
        fail(error);
      },
    );
    return () => {
      current = false;
    };
  }, [wanted, loaded, cwd, host, key, fail]);
  useEffect(() => {
    if (!paths?.length) return;
    const search = new Worker(new URL('./fileSearch.worker.ts', import.meta.url), {
      type: 'module',
    });
    worker.current = search;
    search.onmessage = ({ data }: MessageEvent<{ query: string; results: FileMatch[] }>) =>
      setMatches(data);
    search.onerror = (event) => fail(new Error(`File search failed: ${event.message}`));
    search.postMessage({ paths });
    return () => {
      search.terminate();
      worker.current = null;
    };
  }, [paths, fail]);
  useEffect(() => {
    if (query) worker.current?.postMessage({ query });
  }, [paths, query]);
  return query && matches?.query === query ? matches.results.slice(0, limit) : noFiles;
}
