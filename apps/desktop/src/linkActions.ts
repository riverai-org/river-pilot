import { invoke } from '@tauri-apps/api/core';
import { revealItemInDir } from '@tauri-apps/plugin-opener';
import { copyText } from './clipboard';
import { isEditableTarget } from './contextMenuGuard';
import { fileReference } from './fileReference';
import { ownerSupports } from './HostChip';
import { fileArgs, hostsSnapshot } from './hosts';
import { externalBrowserClickLabel, isExternalBrowserClick, isMac } from './keys';
import { openExternalUrl, openWebUrl, safeWebUrl } from './openLink';
import { report } from './report';
import { showToast } from './Toast';
import {
  isLocalAbsolutePath,
  isWindowsAbsolutePath,
  OPEN_FILE_FINDER,
  OPEN_WORKSPACE_BROWSER,
  supportsInternalBrowser,
  type FileFinderRequest,
  type WorkspaceBrowserRequest,
} from './workspace';

/** A daemon capability: resolves a path's remote forge URL (e.g. GitHub) lazily on demand. */
export const FILE_REMOTE_URL = 'file_remote_url';

export interface RemoteFileUrl {
  url: string;
  forge: string;
}

const inFlightRemoteUrls = new Map<string, Promise<RemoteFileUrl | null>>();

export function clearRemoteFileUrlCache() {
  inFlightRemoteUrls.clear();
}

/**
 * Lazily resolves a file/directory's remote forge URL (e.g. GitHub) on `host`, deduplicating only
 * concurrent in-flight lookups so transient errors never poison future menu opens and subsequent
 * git/file edits are always reflected fresh.
 */
export async function resolveRemoteFileUrl(
  path: string,
  cwd: string,
  host: string | null,
  capabilities: readonly string[],
  hrefForLine?: string,
): Promise<RemoteFileUrl | null> {
  if (!ownerSupports(host ?? undefined, FILE_REMOTE_URL, capabilities)) return null;
  const key = JSON.stringify([host, cwd, path]);
  let pending = inFlightRemoteUrls.get(key);
  if (!pending) {
    pending = invoke<RemoteFileUrl | null>('file_remote_url', {
      path,
      ...fileArgs(cwd, host === null ? null : { host }),
    })
      .then((answer) => (answer && typeof answer.url === 'string' ? answer : null))
      .catch(() => null)
      .finally(() => {
        if (inFlightRemoteUrls.get(key) === pending) inFlightRemoteUrls.delete(key);
      });
    inFlightRemoteUrls.set(key, pending);
  }
  const resolved = await pending;
  if (!resolved) return null;
  const line = hrefForLine ? fileReference(hrefForLine)?.location?.line : undefined;
  return line ? { ...resolved, url: `${resolved.url}#L${line}` } : resolved;
}

export { externalBrowserClickLabel, isExternalBrowserClick };

/** Dispatches an internal browser tab open on macOS, falling back to the OS default browser. */
export function dispatchBrowserTab(url: string, threadId?: string) {
  const safe = safeWebUrl(url);
  if (!safe) {
    void openWebUrl(url).catch((error: unknown) => void report(error, threadId));
    return;
  }
  if (supportsInternalBrowser()) {
    window.dispatchEvent(
      new CustomEvent(OPEN_WORKSPACE_BROWSER, {
        detail: { url: safe, threadId } satisfies WorkspaceBrowserRequest,
      }),
    );
  } else {
    void openExternalUrl(safe).catch((error: unknown) => void report(error, threadId));
  }
}

/**
 * Opens web page `url` in the default browser in place of a browser tab, as Settings can choose
 * (`webLinks.defaultBrowser` in `web-links.toml`). The host checks the address first and refuses
 * any other than `http` or `https` with a host (`browser_open_external`); the refusal is the
 * caller's to report, to the thread whose link it was.
 */
export function openInDefaultBrowser(url: string): Promise<void> {
  return invoke<void>('browser_open_external', { url });
}

/**
 * Opens web page `url` where the user chose in Settings: in the default browser
 * (`openInDefaultBrowser`), or, as by default, in a browser tab. An address the host refuses
 * goes to `threadId`'s agent, as any error of a link does.
 */
export function openWebPage(url: string, threadId: string | undefined, defaultBrowser: boolean) {
  if (defaultBrowser) {
    void openInDefaultBrowser(url).catch((error: unknown) => void report(error, threadId));
  } else dispatchBrowserTab(url, threadId);
}

export async function copyLinkUrl(url: string, anchor?: HTMLElement | null) {
  await copyText(url);
  if (anchor !== undefined) showToast('Copied', anchor);
}

export async function copyLinkPath(path: string, anchor?: HTMLElement | null) {
  await copyText(path);
  if (anchor !== undefined) showToast('Copied', anchor);
}

export async function copyLinkReference(reference: string, anchor?: HTMLElement | null) {
  await copyText(reference);
  if (anchor !== undefined) showToast('Copied', anchor);
}

export async function copyLinkText(text: string, anchor?: HTMLElement | null) {
  await copyText(text);
  if (anchor !== undefined) showToast('Copied', anchor);
}

export async function openLinkDefaultBrowser(url: string) {
  await openExternalUrl(url);
}

export function openLinkBrowserTab(url: string, threadId?: string) {
  dispatchBrowserTab(url, threadId);
}

export function openLinkSidePanel(open: () => void) {
  open();
}

export function openLinkOtherCopy(open: () => void) {
  open();
}

/** Resolves a local file path (including unresolved `~/` home paths) for OS reveal actions. */
export async function resolveLocalRevealPath(path: string, cwd: string): Promise<string> {
  if (isLocalAbsolutePath(path)) return path;
  if (path === '~' || path.startsWith('~/')) {
    const rawHome = hostsSnapshot().self.home;
    if (rawHome) {
      const win = isWindowsAbsolutePath(rawHome);
      const sep = win ? '\\' : '/';
      const trimmed = rawHome.replace(win ? /[\\/]+$/ : /\/+$/, '');
      if (path === '~') return trimmed || sep;
      const rel = win ? path.slice(2).replace(/\//g, '\\') : path.slice(2);
      return `${trimmed}${sep}${rel}`;
    }
    const info = await invoke<{ path: string; kind: string }>('classify_path', {
      path,
      ...fileArgs(cwd, null),
    });
    if (info.kind === 'missing') throw new Error(`File not found: ${info.path}`);
    return info.path;
  }
  if (isLocalAbsolutePath(cwd)) {
    const win = isWindowsAbsolutePath(cwd);
    const sep = win ? '\\' : '/';
    const clean = path.replace(win ? /^\.[\\/]/ : /^\.\//, '');
    const directory = cwd.replace(win ? /[\\/]+$/ : /\/+$/, '');
    return `${directory}${sep}${win ? clean.replace(/\//g, '\\') : clean}`;
  }
  throw new Error(`Cannot resolve local path: ${path}`);
}

export async function revealLinkInFinder(path: string, cwd = '') {
  const resolved = await resolveLocalRevealPath(path, cwd);
  await revealItemInDir(resolved);
}

export function openLinkRemoteForge(
  url: string,
  threadId: string | undefined,
  defaultBrowser: boolean,
) {
  openWebPage(url, threadId, defaultBrowser);
}

export function findFileInWorkspace(query: string, threadId?: string) {
  window.dispatchEvent(
    new CustomEvent(OPEN_FILE_FINDER, {
      detail: { query, threadId } satisfies FileFinderRequest,
    }),
  );
}

const DRAG_SELECT_THRESHOLD_PX = 4;

interface SelectionSnapshot {
  anchorNode: Node | null;
  anchorOffset: number;
  focusNode: Node | null;
  focusOffset: number;
  text: string;
}

interface PointerGesture {
  active: boolean;
  downX: number;
  downY: number;
  moved: boolean;
  selectionBefore: SelectionSnapshot | null;
}

let linkDragTrackerInstalled = false;
let activeGesture: PointerGesture | null = null;
let gestureResetTimer: ReturnType<typeof setTimeout> | undefined;

function snapshotDomSelection(): SelectionSnapshot | null {
  const selection = typeof window !== 'undefined' ? window.getSelection() : null;
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return null;
  const text = selection.toString();
  if (text.length === 0) return null;
  return {
    anchorNode: selection.anchorNode,
    anchorOffset: selection.anchorOffset,
    focusNode: selection.focusNode,
    focusOffset: selection.focusOffset,
    text,
  };
}

function sameSelectionSnapshot(a: SelectionSnapshot | null, b: SelectionSnapshot | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.anchorNode === b.anchorNode &&
    a.anchorOffset === b.anchorOffset &&
    a.focusNode === b.focusNode &&
    a.focusOffset === b.focusOffset &&
    a.text === b.text
  );
}

function resetLinkGesture() {
  activeGesture = null;
  gestureResetTimer = undefined;
}

function ensureLinkDragTracker() {
  if (
    linkDragTrackerInstalled ||
    typeof window === 'undefined' ||
    typeof document === 'undefined'
  ) {
    return;
  }
  linkDragTrackerInstalled = true;

  const onCancel = () => {
    clearTimeout(gestureResetTimer);
    resetLinkGesture();
  };

  const onDown = (event: MouseEvent) => {
    if ((typeof event.button === 'number' && event.button !== 0) || (isMac() && event.ctrlKey)) {
      onCancel();
      return;
    }
    // `mousedown` immediately follows `pointerdown` for the same press; keep
    // the initial snapshot captured at `pointerdown` before default collapse.
    if (event.type === 'mousedown' && activeGesture?.active) return;
    clearTimeout(gestureResetTimer);
    gestureResetTimer = undefined;
    activeGesture = {
      active: true,
      downX: event.clientX,
      downY: event.clientY,
      moved: false,
      selectionBefore: snapshotDomSelection(),
    };
  };

  const onMove = (event: MouseEvent) => {
    if (!activeGesture?.active) return;
    // Ordinary mouse hover with no primary button pressed means a prior press's
    // release was consumed (e.g. by a native context menu); cancel stale state.
    if (typeof event.buttons === 'number' && (event.buttons & 1) === 0) {
      onCancel();
      return;
    }
    if (activeGesture.moved) return;
    if (
      Math.hypot(event.clientX - activeGesture.downX, event.clientY - activeGesture.downY) >=
      DRAG_SELECT_THRESHOLD_PX
    ) {
      activeGesture.moved = true;
    }
  };

  const onUp = (event: MouseEvent) => {
    if (!activeGesture) return;
    if (
      !activeGesture.moved &&
      Math.hypot(event.clientX - activeGesture.downX, event.clientY - activeGesture.downY) >=
        DRAG_SELECT_THRESHOLD_PX
    ) {
      activeGesture.moved = true;
    }
    activeGesture.active = false;
    clearTimeout(gestureResetTimer);
    gestureResetTimer = setTimeout(resetLinkGesture, 0);
  };

  document.addEventListener('pointerdown', onDown, true);
  document.addEventListener('mousedown', onDown, true);
  window.addEventListener('pointermove', onMove, true);
  window.addEventListener('mousemove', onMove, true);
  window.addEventListener('pointerup', onUp, true);
  window.addEventListener('mouseup', onUp, true);
  window.addEventListener('pointercancel', onCancel, true);
  window.addEventListener('contextmenu', onCancel, true);
  window.addEventListener('blur', onCancel);
}

ensureLinkDragTracker();

/**
 * Whether this click is the release of a drag-to-select (or Shift/multi-click
 * selection) gesture rather than an ordinary link click.
 */
export function isDragSelectionClick(
  event: Pick<MouseEvent, 'clientX' | 'clientY' | 'detail'>,
): boolean {
  ensureLinkDragTracker();
  // Keyboard activation (Enter/Space) and programmatic `.click()` have
  // `detail === 0` and must never be suppressed by pointer gesture state.
  if (event.detail === 0) return false;
  const current = snapshotDomSelection();
  if (!current) return false;
  const gesture = activeGesture;
  if (!gesture) return false;
  const movedAtClick =
    gesture.moved ||
    ((event.clientX !== 0 || event.clientY !== 0) &&
      Math.hypot(event.clientX - gesture.downX, event.clientY - gesture.downY) >=
        DRAG_SELECT_THRESHOLD_PX);
  return movedAtClick || !sameSelectionSnapshot(current, gesture.selectionBefore);
}

/**
 * Clears a stale non-editable document selection when a normal click activates
 * a link while text was already selected, so the highlight and floating Quote
 * button dismiss cleanly.
 */
export function clearStaleTextSelection() {
  const selection = typeof window !== 'undefined' ? window.getSelection() : null;
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return;
  const range = selection.getRangeAt(0);
  if (isEditableTarget(range.commonAncestorContainer)) return;
  selection.removeAllRanges();
}

/**
 * Guards a link `onClick` against drag-select gestures while allowing normal
 * zero-drag clicks (even when stale text is already selected elsewhere or on
 * the link itself) to activate the link and clear the stale selection.
 */
export function shouldIgnoreLinkClick(
  event: Pick<MouseEvent, 'clientX' | 'clientY' | 'detail'>,
): boolean {
  if (isDragSelectionClick(event)) return true;
  clearStaleTextSelection();
  return false;
}
