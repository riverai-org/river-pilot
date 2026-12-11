/**
 * Attachment references: the link the composer writes into the message where
 * a file is pasted or dropped, beside the file's tile in the tray. It links
 * the copy the thread's host saved, so the agent reads which file the text
 * means and where it is, and the transcript shows it as a file chip. Until
 * the host has the file, the link points at the upload (`upload:<id>`).
 */

import type { Attachment } from './types';

const UPLOAD = 'upload:';
/** A file the host saved: `attachments/<SHA-256><extension>` (`SaveAttachment` in `core/src/session.rs`). */
const WINDOWS_SAVED =
  /^(?:[a-zA-Z]:[\\/]|\\\\|\/\/[^/]+\/[^/]+[\\/])(?:.*[\\/])?attachments[\\/][0-9a-f]{64}(?:\.[^/\\]*)?$/;
const POSIX_SAVED = /^\/(?!\/)(?:.*\/)?attachments\/[0-9a-f]{64}(?:\.[^/]*)?$/;

function isSaved(path: string): boolean {
  return WINDOWS_SAVED.test(path) || POSIX_SAVED.test(path);
}
const LINK = /\[([^[\]\n]+)\]\((?:<([^<>\n]+)>|([^\s()<>]+))\)/g;

/**
 * Normalizes a Windows drive-letter or UNC path's separators to `/` for
 * Markdown link destinations (`[label](<target>)`) so CommonMark never
 * interprets `\` before ASCII punctuation (`\.`, `\_`, `\-`, `\\`) as an escape.
 */
function markdownAttachmentTarget(target: string): string {
  return /^[a-zA-Z]:[\\/]/.test(target) || target.startsWith('\\\\')
    ? target.replace(/\\/g, '/')
    : target;
}

/** An attachment reference in a written message. */
export interface AttachmentLink {
  label: string;
  /** The saved file's path, or `upload:<id>` while it uploads. */
  target: string;
  start: number;
  end: number;
}

export function attachmentLinks(text: string): AttachmentLink[] {
  const links: AttachmentLink[] = [];
  for (const match of text.matchAll(LINK)) {
    const target = match[2] ?? match[3];
    if (!target.startsWith(UPLOAD) && !isSaved(target)) continue;
    links.push({
      label: match[1],
      target,
      start: match.index,
      end: match.index + match[0].length,
    });
  }
  return links;
}

/** The written reference to `target` under `label`. */
export function attachmentLink(label: string, target: string): string {
  const shown = label.replace(/[[\]\s]+/g, ' ').trim() || 'file';
  return `[${shown}](<${markdownAttachmentTarget(target)}>)`;
}

/** Whether `target` is an upload's, which the host does not have yet. */
export function isUploading(target: string): boolean {
  return target.startsWith(UPLOAD);
}

/** Where an upload's reference points until the host has the file. */
export function uploadTarget(id: string): string {
  return `${UPLOAD}${id}`;
}

/**
 * `name`, numbered before its extension when `text` already refers to
 * another file by it, so pictures pasted as `image.png` stay apart.
 */
export function referenceLabel(name: string, text: string): string {
  const taken = new Set(attachmentLinks(text).map((link) => link.label));
  if (!taken.has(name)) return name;
  const dot = name.lastIndexOf('.');
  const [stem, extension] = dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, ''];
  let number = 2;
  while (taken.has(`${stem} ${number}${extension}`)) number++;
  return `${stem} ${number}${extension}`;
}

/** Links to uploads under way, separated by spaces, each named apart from the files `text` refers to. */
export function uploadLinks(
  uploads: readonly { id: string; name: string }[],
  text: string,
): string {
  let written = text;
  return uploads
    .map(({ id, name }) => {
      const link = attachmentLink(referenceLabel(name, written), uploadTarget(id));
      written += ` ${link}`;
      return link;
    })
    .join(' ');
}

/**
 * `text` with each attachment link `rewrite` returns a string for replaced
 * by it, and each it returns `null` for gone with the space that set it
 * apart. `caret`, a written offset, moves with the text around it.
 */
function rewriteLinks(
  text: string,
  caret: number,
  rewrite: (link: AttachmentLink) => string | null | undefined,
): { text: string; caret: number } {
  let result = '';
  let last = 0;
  let moved = caret;
  for (const link of attachmentLinks(text)) {
    const replacement = rewrite(link);
    if (replacement === undefined) continue;
    let { start, end } = link;
    if (replacement === null) {
      if (text[end] === ' ') end++;
      else if (start > last && text[start - 1] === ' ') start--;
    }
    result += text.slice(last, start) + (replacement ?? '');
    if (caret >= end) moved += (replacement ?? '').length - (end - start);
    else if (caret > start) moved = result.length;
    last = end;
  }
  return { text: result + text.slice(last), caret: moved };
}

/**
 * `text` with every reference to `from` pointing at `to`, or, without `to`,
 * gone with the space that set it apart. `caret`, a written offset, moves
 * with the text around it.
 */
export function retarget(
  text: string,
  from: string,
  to?: string,
  caret = text.length,
): { text: string; caret: number } {
  const fromTarget = markdownAttachmentTarget(from);
  return rewriteLinks(text, caret, (link) =>
    link.target !== from && markdownAttachmentTarget(link.target) !== fromTarget
      ? undefined
      : to === undefined
        ? null
        : attachmentLink(link.label, to),
  );
}

/** A file an upload landed as: where the host saved it, and the name the tray shows. */
export interface LandedFile {
  path: string;
  name: string;
}

/**
 * `text` once upload `id` has landed as `file`, or failed without one. Its
 * links then point at the saved file, and every link to that file reads
 * the same, so the same file pasted twice is the same link, not
 * `name 2.png`: the file's own name when a link already reads that way, or
 * else the name the file's earlier link has. An upload whose link is gone,
 * as after an undo, changes nothing.
 */
export function settle(
  text: string,
  id: string,
  file: LandedFile | undefined,
  caret = text.length,
): { text: string; caret: number } {
  const upload = uploadTarget(id);
  const links = attachmentLinks(text);
  const own = links.find((link) => link.target === upload);
  if (!own) return { text, caret };
  if (!file) return retarget(text, upload, undefined, caret);
  const fileTarget = markdownAttachmentTarget(file.path);
  const matchesFile = (target: string) =>
    target === file.path ||
    markdownAttachmentTarget(target) === fileTarget ||
    (isSaved(target) && sameContent(target, file.path));
  const group = links.filter((link) => link.target === upload || matchesFile(link.target));
  const label = group.some((link) => link.label === file.name)
    ? file.name
    : (group.find((link) => matchesFile(link.target)) ?? own).label;
  return rewriteLinks(text, caret, (link) =>
    link.target === upload || matchesFile(link.target)
      ? attachmentLink(label, file.path)
      : undefined,
  );
}

/**
 * The content a saved file holds: the SHA-256 the host names it by. The host
 * keeps the extension the file was given, and each host saves under its own
 * folder, so `image.png` and `image.PNG` of the same bytes, on this machine or
 * another, are one.
 */
function contentOf(path: string): string {
  if (WINDOWS_SAVED.test(path)) return /([0-9a-f]{64})[^/\\]*$/.exec(path)![1];
  if (POSIX_SAVED.test(path)) return /([0-9a-f]{64})[^/]*$/.exec(path)![1];
  return path;
}

/** Whether two saved files hold the same content. */
export function sameContent(a: string, b: string): boolean {
  return contentOf(a) === contentOf(b);
}

/** The uploads `text` still refers to, by id. */
function uploads(text: string): string[] {
  return attachmentLinks(text).flatMap((link) =>
    link.target.startsWith(UPLOAD) ? [link.target.slice(UPLOAD.length)] : [],
  );
}

/** `text` without references to uploads that never landed, as when the window closed during one. */
export function withoutUploads(text: string): string {
  let result = text;
  for (const id of uploads(text)) result = retarget(result, uploadTarget(id)).text;
  return result;
}

/**
 * What each recently finished upload landed as, or `undefined` when it
 * failed. Older ones are forgotten; an undo that far back starts the
 * composer's history afresh.
 */
const settled = new Map<string, LandedFile | undefined>();
const SETTLED_KEPT = 256;
/** Uploads under way in this window: the thread each was given to, and who waits for it to land. */
const landing = new Map<string, { thread: string; waiters: ((file?: LandedFile) => void)[] }>();

/** Records that upload `id`, given to thread `threadId`, is under way. */
export function beginUpload(id: string, threadId: string) {
  landing.set(id, { thread: threadId, waiters: [] });
}

/** Records what upload `id` landed as, so earlier states of the composer can follow it. */
export function settleUpload(id: string, file: LandedFile | undefined) {
  settled.set(id, file);
  if (settled.size > SETTLED_KEPT) settled.delete(settled.keys().next().value!);
  for (const waiter of landing.get(id)?.waiters ?? []) waiter(file);
  landing.delete(id);
}

/**
 * What upload `id` lands as, for a message other than the one in thread
 * `threadId` it was given to, as when its chip is pasted elsewhere before it
 * lands. Undefined for an upload of `threadId`'s own, which lands there by
 * itself, or one this window knows nothing of.
 */
export function landingOf(id: string, threadId = ''): Promise<LandedFile | undefined> | undefined {
  if (settled.has(id)) return Promise.resolve(settled.get(id));
  const upload = landing.get(id);
  if (!upload || upload.thread === threadId) return undefined;
  return new Promise((resolve) => upload.waiters.push(resolve));
}

/** The uploads `text` links, by id. */
export function uploadsLinked(text: string): string[] {
  return [...new Set(uploads(text))];
}

/**
 * `text` and `caret` as they read once every finished upload has replaced
 * its reference, so the composer's undo history follows a landing upload
 * rather than losing its earlier states.
 */
export function withSettledUploads(text: string, caret: number): { text: string; caret: number } {
  let result = { text, caret };
  if (!text.includes(UPLOAD)) return result;
  const pending = new Set(uploads(text));
  // In the order they landed, as the draft took them: a landing can name
  // the links an earlier one settled.
  for (const [id, file] of settled)
    if (pending.has(id)) result = settle(result.text, id, file, result.caret);
  return result;
}

/** The content of each saved file `text` links. */
function linkedContent(text: string): Set<string> {
  return new Set(
    attachmentLinks(text).flatMap((link) =>
      link.target.startsWith(UPLOAD) ? [] : [contentOf(link.target)],
    ),
  );
}

/** `text` without its links to the content of the saved file at `path`, as when its tile is removed. */
export function unlinkFile(text: string, path: string): string {
  const target = markdownAttachmentTarget(path);
  return rewriteLinks(text, text.length, (link) =>
    link.target === path ||
    markdownAttachmentTarget(link.target) === target ||
    (isSaved(link.target) && sameContent(link.target, path))
      ? null
      : undefined,
  ).text;
}

/** Whether `text` links the content of the saved file at `path`. */
export function linksContent(text: string, path: string): boolean {
  const content = contentOf(path);
  return attachmentLinks(text).some((link) => contentOf(link.target) === content);
}

/** A file a message links but does not hold: its first link's label, and each path its links name. */
export interface LinkedContent {
  label: string;
  /** Every path the message's links name the file's content by, first first; any may be found. */
  targets: string[];
}

/**
 * The saved files an edit from `before` to `after` newly links that the
 * message does not hold, in the order the text first links each: a message
 * pasted or typed from elsewhere names its files by the links in it, and the
 * message takes them.
 */
export function newlyLinked(
  attachments: Attachment[],
  before: string,
  after: string,
): LinkedContent[] {
  if (before === after) return [];
  const was = linkedContent(before);
  const held = new Set(attachments.map((file) => contentOf(file.path)));
  const wanted = new Map<string, LinkedContent>();
  for (const link of attachmentLinks(after)) {
    if (link.target.startsWith(UPLOAD)) continue;
    const content = contentOf(link.target);
    if (was.has(content) || held.has(content)) continue;
    const entry = wanted.get(content);
    if (!entry) wanted.set(content, { label: link.label, targets: [link.target] });
    else if (!entry.targets.includes(link.target)) entry.targets.push(link.target);
  }
  return [...wanted.values()];
}

/** The upload a link's target names, or undefined for a saved file. */
export function uploadOf(target: string): string | undefined {
  return target.startsWith(UPLOAD) ? target.slice(UPLOAD.length) : undefined;
}

/**
 * `text` with each link to a saved file pointing at the attachment with its
 * content, as a message is sent: a file brought from another host is saved
 * on the thread's own under another folder, and the agent reads the link to
 * find the file it was given.
 */
export function canonicalLinks(text: string, attachments: Attachment[]): string {
  const paths = new Map(attachments.map((file) => [contentOf(file.path), file.path]));
  let result = text;
  for (const link of attachmentLinks(text).reverse()) {
    const path = paths.get(contentOf(link.target));
    if (!path || markdownAttachmentTarget(path) === link.target) continue;
    result =
      result.slice(0, link.start) + attachmentLink(link.label, path) + result.slice(link.end);
  }
  return result;
}

/** Whether `text` links upload `id`, or the content of the saved file at `path`. */
export function linksFile(text: string, id: string, path: string): boolean {
  const upload = uploadTarget(id);
  const content = contentOf(path);
  return attachmentLinks(text).some(
    (link) => link.target === upload || contentOf(link.target) === content,
  );
}

/**
 * Files whose links are gone from a message box, by content, newest last,
 * so an undo there can bring them back.
 */
export type Shelf = Map<string, Attachment>;
const SHELVED_KEPT = 64;

/** Puts `file` on `shelf` as its newest file, letting go of the oldest past the limit. */
export function shelve(files: Shelf, file: Attachment) {
  const content = contentOf(file.path);
  files.delete(content);
  files.set(content, file);
  while (files.size > SHELVED_KEPT) files.delete(files.keys().next().value!);
}

/** The file on `shelf` with the content of the saved file at `path`. */
export function shelved(files: Shelf, path: string): Attachment | undefined {
  return files.get(contentOf(path));
}

/**
 * The files a message keeps when an edit takes its text from `before` to
 * `after`. A file the edit removed the last link to, by content, goes onto
 * `shelf`, and one whose content the edit links again from it, as an undo
 * or a paste of its cut chip does, comes back. A file the edit did not
 * touch stays, linked or not, as in a draft from before links. Returns
 * `attachments` itself when nothing changed.
 */
/** A picture the composer named `Image N` (`pictureNames.ts`). */
function namedPicture(file: Attachment): boolean {
  return file.mediaType.startsWith('image/') && /^Image \d+$/.test(file.name);
}

export function relinkFiles(
  attachments: Attachment[],
  before: string,
  after: string,
  shelf?: Shelf,
  /** Keep pictures named `Image N` whose links go: only where a tile can take them out. */
  keepPictures = false,
): Attachment[] {
  if (before === after) return attachments;
  const was = linkedContent(before);
  const is = linkedContent(after);
  // In the message box a picture named `Image N` stays until its tile takes it
  // out: a link to it is only a mention, so deleting or cutting one leaves the
  // picture. Elsewhere (a queued message's editor) its link is all there is.
  const kept = attachments.filter((file) => {
    const content = contentOf(file.path);
    return (keepPictures && namedPicture(file)) || is.has(content) || !was.has(content);
  });
  if (shelf) for (const file of attachments) if (!kept.includes(file)) shelve(shelf, file);
  const back: Attachment[] = [];
  for (const content of is) {
    const file = !was.has(content) && shelf?.get(content);
    if (file && ![...kept, ...back].some((held) => contentOf(held.path) === content))
      back.push(file);
  }
  return kept.length === attachments.length && !back.length ? attachments : [...kept, ...back];
}

/** Each thread's shelf: the box's undo history does not outlive the window either. */
const shelves = new Map<string, Shelf>();

/** Thread `threadId`'s shelf of unlinked files. */
export function shelf(threadId: string): Shelf {
  let files = shelves.get(threadId);
  if (!files) shelves.set(threadId, (files = new Map()));
  return files;
}
