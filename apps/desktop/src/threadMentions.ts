/** Thread mentions: `@` completions in the composer and the `thread:<id>`
 * links they insert. The backend attaches each mentioned thread's context to
 * the prompt it hands the agent (`src-tauri/src/mentions.rs`). */

import { isPicture, mediaTypeOf } from './attachmentPreviews';
import { attachmentLinks } from './attachmentReferences';
import type { PlanSummary, Thread } from './types';

export interface MentionCandidate {
  id: string;
  title: string;
  lastUsedAt?: string;
  placement: 'active' | 'backlog' | 'retired';
  /** The host id of the daemon that owns the thread; absent means this machine. */
  host?: string;
  /** The thread's workspace directory, for resolving file links in peer messages. */
  cwd?: string;
  /** Legacy remote host prefix on `cwd`, when present. */
  remote?: string | null;
  /** What the thread is working on, for the stage of a plan it owns. */
  status?: Thread['status'];
  requestId?: Thread['requestId'];
  peerOnly?: Thread['peerOnly'];
}

/** The thread ID a Markdown link href refers to, when it is a thread link. */
export function threadReference(href: string | undefined): string | undefined {
  const match = href && /^thread:([\w-]+)$/.exec(href);
  return match ? match[1] : undefined;
}

function sanitizeMentionLabel(title: string, fallback: string, collapseSpaces = false): string {
  const cleaned = title.replace(/[[\]\\\r\n]/g, ' ');
  return (collapseSpaces ? cleaned.replace(/\s+/g, ' ') : cleaned).trim() || fallback;
}

/** The one written form of a thread reference: the link the composer inserts
 * for a chosen thread and the text "Copy thread reference" puts on the
 * clipboard. Pasted anywhere in a message it renders as the same chip. */
export function mentionToken(thread: Pick<MentionCandidate, 'id' | 'title'>): string {
  return `[@${sanitizeMentionLabel(thread.title, thread.id)}](thread:${thread.id})`;
}

/** The written form of a brief reference inserted into the composer or copied
 * from a brief. Renders as a brief chip in the composer and in sent messages. */
export function briefMentionToken(brief: Pick<PlanSummary, 'id' | 'title'>): string {
  return `[${sanitizeMentionLabel(brief.title, brief.id, true)}](brief:${brief.id})`;
}

/** The `@query` under the caret, as the span it occupies in `text`. */
export function mentionQuery(
  text: string,
  caret: number,
): { start: number; end: number; query: string } | undefined {
  const match = /(^|\s)@([^\s@]*)$/.exec(text.slice(0, caret));
  if (!match) return;
  return { start: caret - match[2].length - 1, end: caret, query: match[2] };
}

/** Threads matching `query`, best first: title prefix, then word prefix, then
 * any substring, each group newest first. The current thread is excluded. */
export function matchThreads<T extends MentionCandidate>(
  threads: readonly T[],
  query: string,
  current: string,
  limit = 8,
): T[] {
  const needle = fold(query);
  const ranked = threads.flatMap((thread) => {
    if (thread.id === current) return [];
    const title = fold(thread.title);
    const rank = !needle
      ? 0
      : title.startsWith(needle)
        ? 0
        : title.split(/\s+/).some((word) => word.startsWith(needle))
          ? 1
          : title.includes(needle)
            ? 2
            : -1;
    return rank < 0 ? [] : [{ thread, rank }];
  });
  ranked.sort(
    (a, b) =>
      a.rank - b.rank ||
      placementOrder(a.thread) - placementOrder(b.thread) ||
      (b.thread.lastUsedAt ?? '').localeCompare(a.thread.lastUsedAt ?? ''),
  );
  return ranked.slice(0, limit).map((entry) => entry.thread);
}

/** Briefs matching `query`, best first: title prefix, word prefix, title
 * substring, then summary substring, each group newest first. */
export function matchBriefs<T extends Pick<PlanSummary, 'id' | 'title' | 'summary' | 'at'>>(
  briefs: readonly T[],
  query: string,
  limit = 5,
): T[] {
  const needle = fold(query);
  const ranked = briefs.flatMap((brief) => {
    const title = fold(brief.title);
    const summary = fold(brief.summary);
    const rank = !needle
      ? 0
      : title.startsWith(needle)
        ? 0
        : title.split(/\s+/).some((word) => word.startsWith(needle))
          ? 1
          : title.includes(needle)
            ? 2
            : summary.includes(needle)
              ? 3
              : -1;
    return rank < 0 ? [] : [{ brief, rank }];
  });
  ranked.sort((a, b) => {
    if (a.rank !== b.rank) return a.rank - b.rank;
    const diff = (Date.parse(b.brief.at) || 0) - (Date.parse(a.brief.at) || 0);
    return diff || b.brief.at.localeCompare(a.brief.at);
  });
  return ranked.slice(0, limit).map((entry) => entry.brief);
}

/** Case- and accent-insensitive comparison form. */
function fold(text: string): string {
  return text.normalize('NFD').replace(/\p{M}/gu, '').toLocaleLowerCase();
}

function placementOrder(thread: MentionCandidate): number {
  return thread.placement === 'retired' ? 1 : 0;
}

/** A chip as it sits in the composer: `start..end` in the written text,
 * `shownStart..shownEnd` in the text the composer shows. */
export interface ShownMention {
  /** The thread's ID, the brief's ID, or the file an attachment reference links. */
  id: string;
  /** Set for a pasted or dropped file's reference (`attachmentReferences.ts`). */
  attachment?: true;
  /** Set for a `[Title](brief:<id>)` reference. */
  brief?: true;
  /** Set for an attachment reference to a picture: its chip shows a thumbnail. */
  picture?: true;
  label: string;
  /** What the composer shows for it: the label, with an attachment's padding (`chipText`). */
  text: string;
  start: number;
  end: number;
  shownStart: number;
  shownEnd: number;
}

/** What the composer shows for a written message: every thread link reads
 * as its `@label`, every brief link as its title, and every attachment
 * reference as the file's name, which the composer draws as one chip. */
export interface ComposerText {
  shown: string;
  mentions: ShownMention[];
}

/** An attachment chip's padding at each end: a narrow space that does not break. */
export const CHIP_PAD = '\u202F';
/** Room for a picture's thumbnail ahead of its name: two figure spaces, which do not break. */
export const THUMBNAIL_ROOM = '\u2007\u2007';

/** Whether an attachment reference is to a picture: by its label's extension, which names
 * the file the user gave, else by the saved file's, or as a pasted picture's `Image N`. */
function pictureLink(target: string, label: string): boolean {
  const named = mediaTypeOf(label);
  if (named !== 'application/octet-stream') return isPicture(named);
  return /^Image \d+$/.test(label) || isPicture(mediaTypeOf(target));
}

/**
 * What the composer shows for an attachment chip. The box draws its own
 * text, and the chip is painted behind it, so its padding and a picture's
 * thumbnail need room in the shown text: spaces that never break, which the
 * written text never holds. Drawn padding would reach past the text, and the
 * caret beside the chip would show inside it.
 */
export function chipText(label: string, picture: boolean): string {
  return `${CHIP_PAD}${picture ? THUMBNAIL_ROOM : ''}${label}${CHIP_PAD}`;
}

const MENTION_LINK = /\[(@[^\]\n]*)\]\(thread:([\w-]+)\)/g;
const BRIEF_LINK = /\[([^[\]\n]+)\]\(brief:([\w-]+)\)/g;

export function composerText(text: string): ComposerText {
  const links = [
    ...[...text.matchAll(MENTION_LINK)].map((match) => ({
      id: match[2],
      label: match[1],
      attachment: false as const,
      brief: false as const,
      start: match.index,
      end: match.index + match[0].length,
    })),
    ...[...text.matchAll(BRIEF_LINK)].map((match) => ({
      id: match[2],
      label: match[1],
      attachment: false as const,
      brief: true as const,
      start: match.index,
      end: match.index + match[0].length,
    })),
    ...attachmentLinks(text).map((link) => ({
      ...link,
      id: link.target,
      attachment: true as const,
      brief: false as const,
    })),
  ].sort((a, b) => a.start - b.start);
  const mentions: ShownMention[] = [];
  let shown = '';
  let last = 0;
  for (const { id, attachment, brief, label, start, end } of links) {
    if (start < last) continue;
    shown += text.slice(last, start);
    const picture = attachment && pictureLink(id, label);
    const chip = attachment ? chipText(label, picture) : label;
    mentions.push({
      id,
      ...(attachment && { attachment }),
      ...(brief && { brief }),
      ...(picture && { picture }),
      label,
      text: chip,
      start,
      end,
      shownStart: shown.length,
      shownEnd: shown.length + chip.length,
    });
    shown += chip;
    last = end;
  }
  return { shown: shown + text.slice(last), mentions };
}

/** A written message as plain text: each link as its label, with no chip's room. */
export function plainText(text: string): string {
  const view = composerText(text);
  let plain = '';
  let last = 0;
  for (const mention of view.mentions) {
    plain += view.shown.slice(last, mention.shownStart) + mention.label;
    last = mention.shownEnd;
  }
  return plain + view.shown.slice(last);
}

/** The written offset of a shown offset. An offset inside a chip resolves to
 * the chip's start or end, per `side`. */
export function writtenOffset(view: ComposerText, shown: number, side: 'start' | 'end'): number {
  let delta = 0;
  for (const mention of view.mentions) {
    if (shown <= mention.shownStart) break;
    if (shown < mention.shownEnd) return side === 'start' ? mention.start : mention.end;
    delta = mention.end - mention.shownEnd;
  }
  return shown + delta;
}

/** The shown offset of a written offset; inside a link it is the chip's end. */
export function shownOffset(view: ComposerText, written: number): number {
  let delta = 0;
  for (const mention of view.mentions) {
    if (written <= mention.start) break;
    if (written < mention.end) return mention.shownEnd;
    delta = mention.end - mention.shownEnd;
  }
  return written - delta;
}

/** An edit of the written text: `from..to` replaced by `inserted`. */
export interface WrittenEdit {
  text: string;
  caret: number;
  shown: string;
  shownCaret: number;
  from: number;
  to: number;
  inserted: string;
}

/** Applies an edit of the shown text to the written text. `selection` is the
 * shown selection just before the edit, when known; it pins a replacement
 * of selected text exactly. Otherwise `caret`, the shown caret after the
 * edit, places an ambiguous change. Any edit that touches part of a chip
 * removes the whole chip. */
export function applyShownEdit(
  text: string,
  nextShown: string,
  caret: number,
  selection?: readonly [number, number],
): WrittenEdit {
  const view = composerText(text);
  const shown = view.shown;
  let prefix: number;
  let removedEnd: number;
  const [selected, selectedEnd] = selection ?? [0, 0];
  if (
    selected < selectedEnd &&
    nextShown.length >= shown.length - (selectedEnd - selected) &&
    nextShown.startsWith(shown.slice(0, selected)) &&
    nextShown.endsWith(shown.slice(selectedEnd))
  ) {
    prefix = selected;
    removedEnd = selectedEnd;
  } else {
    const limit = Math.min(shown.length, nextShown.length);
    let suffix = 0;
    while (suffix < limit && shown.at(-1 - suffix) === nextShown.at(-1 - suffix)) suffix++;
    suffix = Math.min(suffix, Math.max(0, nextShown.length - caret));
    prefix = 0;
    while (prefix < limit - suffix && shown[prefix] === nextShown[prefix]) prefix++;
    removedEnd = shown.length - suffix;
  }
  const inserted = nextShown.slice(prefix, nextShown.length - (shown.length - removedEnd));
  const from = writtenOffset(view, prefix, prefix === removedEnd ? 'end' : 'start');
  const to = writtenOffset(view, removedEnd, 'end');
  const next = text.slice(0, from) + inserted + text.slice(to);
  const nextView = composerText(next);
  const written = from + inserted.length;
  return {
    text: next,
    caret: written,
    shown: nextView.shown,
    shownCaret: shownOffset(nextView, written),
    from,
    to,
    inserted,
  };
}

/** Moves selection ends out of chips. An end that steps into a chip from one
 * of its edges leaves through the other, so arrow keys and Shift+arrow cross
 * a chip in one move both ways. Otherwise a caret goes to the nearer edge and
 * a selection widens to cover the chip. */
export function snapSelection(
  view: ComposerText,
  start: number,
  end: number,
  previous: readonly [number, number],
): [number, number] {
  const snap = (offset: number, before: number, widen?: 'start' | 'end') => {
    const chip = view.mentions.find((m) => m.shownStart < offset && offset < m.shownEnd);
    if (!chip) return offset;
    if (before === chip.shownStart) return chip.shownEnd;
    if (before === chip.shownEnd) return chip.shownStart;
    if (widen) return widen === 'start' ? chip.shownStart : chip.shownEnd;
    return offset - chip.shownStart <= chip.shownEnd - offset ? chip.shownStart : chip.shownEnd;
  };
  if (start === end) {
    const caret = snap(start, previous[0] === previous[1] ? previous[0] : -1);
    return [caret, caret];
  }
  const snappedStart = snap(start, previous[0], 'start');
  const snappedEnd = snap(end, previous[1], 'end');
  return [Math.min(snappedStart, snappedEnd), Math.max(snappedStart, snappedEnd)];
}
