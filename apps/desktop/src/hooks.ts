import { type RefObject, createContext, useEffect, useState } from 'react';
import * as api from './api';
import {
  type AttachmentFilePreview,
  heldAttachmentPreview,
  readAttachmentPreview,
} from './filePreviews';
import { heldImage, readImage } from './imageReads';
import { launchCommitted } from './compose';
import { submit, submitAnswer } from './outbox';
import type { Location } from './navigation';
import type { SettingTarget } from './settingsIndex';
import type { MentionCandidate } from './threadMentions';
import type { Action, Answer, Attachment, NeedsHuman, PlanSummary } from './types';
import { showTranscriptItem } from './transcriptAnchor';

/** Where a transcript's cards send their actions; tests stand in their own. */
export interface ThreadActions {
  act(action: Action): Promise<unknown>;
  /** `note` is the user's note for the whole form, for a question asked as one. */
  answer(
    threadId: string,
    id: string,
    answers: Record<string, Answer>,
    note?: string,
  ): Promise<unknown>;
  /** Sends the thread a message that asks about one of its questions. */
  explain(threadId: string, prompt: string): Promise<unknown>;
}
export const localActions: ThreadActions = {
  act: (action) => api.act(action),
  answer: (threadId, id, answers, note) => submitAnswer(threadId, id, answers, note),
  explain: async (threadId, prompt) => {
    await launchCommitted();
    await submit(
      { id: crypto.randomUUID(), threadId, prompt, skills: [], attachments: [], delivery: 'steer' },
      null,
    );
  },
};
export const Actions = createContext<ThreadActions>(localActions);

/**
 * Where the transcript's file references live. `local` is false for a thread on another
 * host: images load through `readImage` there, and paths get no local filesystem actions.
 */
export interface FileAccess {
  local: boolean;
  /** The image as a data: URL, and the path it was read from on its host. */
  readImage(
    path: string,
    cwd: string,
    host: string | null,
  ): Promise<{ url: string; path?: string }>;
  /** The image last read from `path`, if it is still held: shown while it is read again. */
  heldImage?(
    path: string,
    cwd: string,
    host: string | null,
  ): { url: string; path?: string } | undefined;
  /** Bounded preview of a non-picture attachment (rendered PDF page, text snippet, or binary size). */
  readAttachmentPreview?(
    path: string,
    cwd: string,
    host: string | null,
  ): Promise<AttachmentFilePreview>;
  /** The attachment preview last read from `path`, if still held in memory. */
  heldAttachmentPreview?(
    path: string,
    cwd: string,
    host: string | null,
  ): AttachmentFilePreview | undefined;
}
export const localFiles: FileAccess = {
  local: true,
  readImage,
  heldImage,
  readAttachmentPreview,
  heldAttachmentPreview,
};
/** The host the files around the current surface are on; `null` is this machine. */
export const FileHost = createContext<string | null>(null);
/** The thread the files around the current surface are its: a file link there that cannot
 * open is reported to its agent. Absent where no thread owns them. */
export const FileThread = createContext<string | undefined>(undefined);
export const Files = createContext<FileAccess>(localFiles);

/**
 * Drafts whose thread disappeared: the threads that exist on this host, and
 * how to carry such a draft into a new thread.
 */
export const DraftRecovery = createContext<
  | {
      threadIds: ReadonlySet<string>;
      /** Opens a new thread with `contents` in its composer, saved to disk. */
      restore(contents: { text: string; attachments: Attachment[] }): Promise<void>;
    }
  | undefined
>(undefined);

/** Thread titles by ID, for labeling messages one thread sent another. */
export const ThreadTitles = createContext<Record<string, string>>({});
/** Choices a decision's thread would make: matching options are marked in the question below. */
export const Recommendation = createContext<readonly string[] | undefined>(undefined);

const NO_RECOMMENDATIONS: readonly string[] = Object.freeze([]);
const legacyRecommendationCache = new WeakMap<object, { value: string; list: readonly string[] }>();

/**
 * The recommended choices on a decision or question, falling back to the legacy
 * single `recommendation` field when talking to an older daemon. Returns a stable
 * array reference for the same source object so React contexts avoid spurious renders.
 */
export function recommendedOptions(
  source: { recommendation?: string; recommendations?: readonly string[] } | undefined,
): readonly string[] {
  if (!source) return NO_RECOMMENDATIONS;
  if (source.recommendations?.length) return source.recommendations;
  if (!source.recommendation) return NO_RECOMMENDATIONS;
  const cached = legacyRecommendationCache.get(source);
  if (cached && cached.value === source.recommendation) return cached.list;
  const list = Object.freeze([source.recommendation]);
  legacyRecommendationCache.set(source, { value: source.recommendation, list });
  return list;
}
/** Open decisions by the transcript item that asks them: a question shows its brief beside it. */
export const DecisionBriefs = createContext<ReadonlyMap<string, NeedsHuman>>(new Map());
/**
 * Whether Markdown here is a thread's chat. The chat's links to pull requests
 * show the PR's status and a preview, and opening one of its PR, thread, file
 * or web links is reported as `link_opened`.
 */
export const ChatMarkdown = createContext(false);
/** Opens a thread, at `destination` when given: a plan chip opens its plan there. */
export const OpenThread = createContext<
  ((id: string, destination?: Partial<Location>) => void) | undefined
>(undefined);
/** Opens a brief in the workspace side pane without switching the active thread to its owner. */
export const OpenBrief = createContext<((brief: PlanSummary) => void) | undefined>(undefined);
/** Opens a warp filter in the sidebar (`warp:<id>` links). */
export const OpenWarp = createContext<((id: string) => void) | undefined>(undefined);
/** Opens Settings, on `target` when given. */
export const OpenSettings = createContext<((target?: SettingTarget) => void) | undefined>(
  undefined,
);
/** Navigates an in-app `river-pilot://thread/<id>` deep link. */
export const OpenRiverPilotLink = createContext<((url: string) => void) | undefined>(undefined);
/**
 * Opens an `http(s)://` URL the user clicked in River Pilot's built-in browser tab (macOS), or
 * in the default browser where Settings says so; a failure to open it rejects, for the link's
 * surface to report.
 */
export const OpenBrowserTab = createContext<((url: string) => Promise<void> | void) | undefined>(
  undefined,
);
/** The open thread's folder and how its transcript opens a file, for the paths tool calls name. */
export const ToolFiles = createContext<{ cwd: string; open(path: string): void } | undefined>(
  undefined,
);
/**
 * Shows transcript item `id` from a link inside the conversation holding
 * `from`. A thread's chat also loads older pages until the item is there.
 */
export const ShowTranscriptItem = createContext<(from: Element, id: string) => void>(
  (from, id) => void showTranscriptItem(from, id),
);
/** Every thread the composer can mention with `@`, for completion. */
export const ThreadDirectory = createContext<readonly MentionCandidate[]>([]);
/** Tool calls the thread's agent session is executing, and how to stop one. */
/** What this window's daemon listed in its link hello (`useDaemonCapabilities`). */
export const DaemonCapabilities = createContext<readonly string[]>([]);
/** Whether the open thread's host has stopped answering: its live counters hold still. */
export const OwnerSilent = createContext(false);
/** Whether this window is an isolated shared-client window (`SHARED_CLIENT`), where sharing is unavailable. */
export const SharedClient = createContext(false);

export const RunningCalls = createContext<
  { running: ReadonlySet<string>; stop(call: string): Promise<void> } | undefined
>(undefined);

// One Escape press closes one thing; later listeners see the press was spent.
const claimed = new WeakSet<Event>();

/** Takes an unspent Escape press for the caller; false for any other event. */
export function claimEscape(e: KeyboardEvent): boolean {
  if (e.key !== 'Escape' || claimed.has(e)) return false;
  claimed.add(e);
  e.preventDefault();
  return true;
}

// Blocking dialogs, menus, and popovers (`useEscape`) that take Escape above previews and sheets.
let escapeModals = 0;
// In-sheet pane overlays such as a find bar (`useEscapeOverlay`) that take Escape before a sheet.
let escapePaneOverlays = 0;
// Hover/peek previews (`useEscapePreview`) that sit above a sheet (`useEscapeBeneath`) but below dialogs/menus (`useEscape`).
let escapePreviews = 0;
// Sheets registered with `useEscapeBeneath`.
let escapeSheets = 0;

export function useEscape(active: boolean, close: () => void) {
  useEffect(() => {
    if (!active) return;
    escapeModals += 1;
    const onKey = (e: KeyboardEvent) => {
      if (claimEscape(e)) close();
    };
    window.addEventListener('keydown', onKey);
    return () => {
      escapeModals -= 1;
      window.removeEventListener('keydown', onKey);
    };
  }, [active, close]);
}

/**
 * `useEscape` for a hover/focus preview that sits above a containing sheet
 * (`useEscapeBeneath`) and in-pane bars (`useEscapeOverlay`) while yielding
 * Escape to blocking dialogs and menus (`useEscape`) opened above it.
 */
export function useEscapePreview(active: boolean, close: () => void) {
  useEffect(() => {
    if (!active) return;
    escapePreviews += 1;
    const onKey = (e: KeyboardEvent) => {
      if (escapeModals === 0 && claimEscape(e)) close();
    };
    window.addEventListener('keydown', onKey);
    return () => {
      escapePreviews -= 1;
      window.removeEventListener('keydown', onKey);
    };
  }, [active, close]);
}

/**
 * `useEscape` for a sheet that dialogs, menus, find bars, and previews open
 * over: while any of them is open the press is theirs, whichever opened first.
 */
export function useEscapeBeneath(active: boolean, close: () => void) {
  useEffect(() => {
    if (!active) return;
    escapeSheets += 1;
    const onKey = (e: KeyboardEvent) => {
      if (
        escapeModals === 0 &&
        escapePaneOverlays === 0 &&
        escapePreviews === 0 &&
        escapeSheets === 1 &&
        claimEscape(e)
      ) {
        close();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => {
      escapeSheets -= 1;
      window.removeEventListener('keydown', onKey);
    };
  }, [active, close]);
}

/** Marks an active overlay (such as a find bar inside a sheet) that takes Escape before `useEscapeBeneath`. */
export function useEscapeOverlay(active: boolean) {
  useEffect(() => {
    if (!active) return;
    escapePaneOverlays += 1;
    return () => {
      escapePaneOverlays -= 1;
    };
  }, [active]);
}

/** Escape belongs to the app. Unhandled, WebKit passes it up the responder
 * chain and AppKit's `cancelOperation:` takes the window out of full screen. */
export function keepEscapeInApp() {
  window.addEventListener(
    'keydown',
    (e) => {
      if (e.key === 'Escape') e.preventDefault();
    },
    true,
  );
}

/**
 * Escape, or a press or click anywhere outside `inside`, closes a popover. `inside` may name
 * several elements, such as a button and the menu it opens elsewhere in the page.
 */
export function useDismiss(
  active: boolean,
  inside: RefObject<HTMLElement | null> | RefObject<HTMLElement | null>[],
  close: () => void,
) {
  useEscape(active, close);
  useEffect(() => {
    if (!active) return;
    const refs = Array.isArray(inside) ? inside : [inside];
    const onPress = (e: Event) => {
      const elements = refs.flatMap((ref) => ref.current ?? []);
      if (elements.length && !elements.some((element) => element.contains(e.target as Node)))
        close();
    };
    const types = ['pointerdown', 'mousedown', 'click'];
    for (const type of types) document.addEventListener(type, onPress, true);
    return () => {
      for (const type of types) document.removeEventListener(type, onPress, true);
    };
  }, [active, inside, close]);
}

/** A click on the backdrop itself (not the dialog inside it) closes a modal. */
export function onBackdropClick(close: () => void) {
  return (e: React.MouseEvent<HTMLDivElement>) => {
    if (e.target === e.currentTarget) close();
  };
}

/**
 * `true` only once `active` has held for `delayMs`: a placeholder that
 * would flash for a fast operation never appears at all.
 */
export function useDelayedFlag(active: boolean, delayMs: number): boolean {
  // Each active period is its own generation, so the flag starts over
  // every time instead of showing at once after the first timer fired.
  const [generation, setGeneration] = useState(0);
  const [shownGeneration, setShownGeneration] = useState(-1);
  const [wasActive, setWasActive] = useState(active);
  if (active !== wasActive) {
    setWasActive(active);
    if (active) setGeneration((value) => value + 1);
  }
  useEffect(() => {
    if (!active) return;
    const timer = setTimeout(() => setShownGeneration(generation), delayMs);
    return () => clearTimeout(timer);
  }, [active, delayMs, generation]);
  return active && shownGeneration === generation;
}
