import { useSyncExternalStore } from 'react';
import { attachmentMediaType, keepPreview, readPreview } from './attachmentPreviews';
import { saveAttachment } from './attachments';
import type { Upload } from './ComposerAttachments';
import { launchCommitted } from './compose';
import { forgetFormNote } from './formNotes';
import { errorText, report } from './report';
import type { Attachment, Item } from './types';

/**
 * The pictures of each question's unsent answer, and those on their way into
 * it, held outside the card that took them: a card folds away and comes back,
 * or shows in two places, while a picture is still being saved on its thread's
 * host. Every card of a question shows the same pictures.
 *
 * Each question is named by the key its unsent answer is kept under in this
 * window's storage. Its pictures are kept under their own key beside it, and
 * while it has any, its choices and text move to a key of their own too. A
 * build from before answers carried pictures reads neither: it shows an empty
 * form, never the answer without its pictures, and removes nothing. The whole
 * answer waits for a build that shows it, which drops it if the question was
 * answered meanwhile. Kept under the one key again once no build the app can
 * be rolled back to predates answers with pictures.
 */
export interface AnswerUploads {
  /** Pictures being saved, in the order they were given. */
  uploading: readonly Upload[];
  /** Why the last file given was not added; empty for none. */
  declined: string;
}

const idle: AnswerUploads = { uploading: [], declined: '' };
const none: readonly Attachment[] = [];
const pending = new Map<string, AnswerUploads>();
/** The pictures of each answer read or changed since the window opened. */
const pictures = new Map<string, readonly Attachment[]>();
/** Each question's last upload: the next one lands after it. */
const tails = new Map<string, Promise<unknown>>();
const listeners = new Set<() => void>();
let version = 0;
/**
 * How many times each answer's uploads were taken back. A picture given
 * before the latest lands nowhere: the user has since skipped the question.
 */
const takenBack = new Map<string, number>();
/** Rises when a fresh window would start, which takes every upload back. */
let fresh = 0;
const stamp = (key: string) => `${fresh}:${takenBack.get(key) ?? 0}`;
const picturesKey = (key: string) => `${key}:pictures`;
/** Where an answer's choices and text are kept while it has pictures. */
const picturedDraftKey = (key: string) => `${key}:draft`;

/** The key the choices and text of the unsent answer named `key` are kept under now. */
export function answerDraftKey(key: string) {
  return answerPictures(key).length ? picturedDraftKey(key) : key;
}

/** The saved choices and text of the unsent answer named `key`, as JSON. */
export function readAnswerDraft(key: string) {
  return localStorage.getItem(picturedDraftKey(key)) ?? localStorage.getItem(key);
}

/**
 * Removes the saved choices and text of the answer named `key`, and with
 * `pictures` its pictures too: it was sent, or its question was answered
 * another way.
 */
export function dropAnswerDraft(key: string, pictures: boolean) {
  try {
    localStorage.removeItem(picturedDraftKey(key));
    localStorage.removeItem(key);
  } catch (error) {
    void report(error);
  }
  if (pictures) setAnswerPictures(key, []);
}

function changed() {
  version++;
  for (const listener of listeners) listener();
}

function update(key: string, edit: (state: AnswerUploads) => AnswerUploads) {
  const next = edit(pending.get(key) ?? idle);
  if (next.uploading.length || next.declined) pending.set(key, next);
  else pending.delete(key);
  changed();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/**
 * Renders its caller again whenever any answer's pictures or uploads change;
 * `answerPictures` and `answerUploads` read them.
 */
export function useAnswerUploads() {
  return useSyncExternalStore(subscribe, () => version);
}

export function answerUploads(key: string): AnswerUploads {
  return pending.get(key) ?? idle;
}

/** The pictures of the unsent answer kept under `key`, in the order they were given. */
export function answerPictures(key: string): readonly Attachment[] {
  const held = pictures.get(key);
  if (held) return held;
  let saved: readonly Attachment[] = none;
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(picturesKey(key)) ?? 'null');
    if (Array.isArray(parsed)) {
      const read = parsed.filter(
        (entry: unknown): entry is Attachment =>
          !!entry &&
          typeof entry === 'object' &&
          'path' in entry &&
          typeof entry.path === 'string' &&
          'name' in entry &&
          typeof entry.name === 'string' &&
          'mediaType' in entry &&
          typeof entry.mediaType === 'string',
      );
      if (read.length) saved = read;
    }
  } catch {
    // Pictures that cannot be read are not shown; the files stay on their host.
  }
  pictures.set(key, saved);
  return saved;
}

/** Makes `next` the pictures of the unsent answer kept under `key`, in every card that shows it. */
export function setAnswerPictures(key: string, next: readonly Attachment[]) {
  if (!next.length && !answerPictures(key).length) return;
  pictures.set(key, next.length ? next : none);
  try {
    // The choices and text go where an answer with, or without, pictures is kept.
    // Those already kept with pictures win over any under the plain key: an earlier
    // build that ran meanwhile saves the empty form it shows there.
    const [from, to] = next.length ? [key, picturedDraftKey(key)] : [picturedDraftKey(key), key];
    const draft = localStorage.getItem(from);
    if (draft !== null) {
      if (!next.length || localStorage.getItem(to) === null) localStorage.setItem(to, draft);
      localStorage.removeItem(from);
    }
    if (next.length) localStorage.setItem(picturesKey(key), JSON.stringify(next));
    else localStorage.removeItem(picturesKey(key));
  } catch (error) {
    void report(error);
  }
  changed();
}

/** The refused answers whose pictures were brought back to their form, by refusal and key. */
const restored = new Set<string>();

/**
 * Brings back the pictures of the answer named `key` that the host refused as
 * `refusal`, once in this window however many cards show the question, and
 * only into an answer that holds none: pictures taken out or added since stay
 * as the user left them.
 */
export function restoreAnswerPictures(refusal: string, key: string, from: readonly Attachment[]) {
  const mark = `${refusal}\u0000${key}`;
  if (restored.has(mark)) return;
  restored.add(mark);
  if (from.length && !answerPictures(key).length) setAnswerPictures(key, from);
}

/** Says why a file was not added to the answer kept under `key`; `''` takes the note away. */
export function declineUpload(key: string, declined: string) {
  if (answerUploads(key).declined !== declined) update(key, (state) => ({ ...state, declined }));
}

/**
 * Takes back the pictures still on their way into the answer kept under
 * `key`: the user skipped its question, and a picture given before that must
 * not turn the skip back into an answer when it lands.
 */
export function takeBackUploads(key: string) {
  if (!answerUploads(key).uploading.length) return;
  takenBack.set(key, (takenBack.get(key) ?? 0) + 1);
  // A picture given next does not wait its turn behind one that lands nowhere.
  tails.delete(key);
  update(key, (state) => ({ ...state, uploading: [] }));
}

/**
 * Lets go of the unsent answer to a question that is no longer open, whether
 * it was answered here or elsewhere, skipped, or dismissed: nothing can send
 * it now. A picture still on its way lands nowhere, and an answer that holds
 * pictures goes. Called for every item the window hears of, so it holds
 * whether or not a card for the question is on screen.
 */
export function forgetResolvedAnswer(item: Item) {
  if (item.kind !== 'question' || item.state === 'pending') return;
  // A form's unsent note goes with it.
  forgetFormNote(item);
  for (const question of item.request?.questions ?? []) {
    const key = `river-pilot:question:${item.threadId}:${question.id}`;
    takeBackUploads(key);
    const held = pictures.get(key)?.length ?? localStorage.getItem(picturesKey(key)) !== null;
    if (held) dropAnswerDraft(key, true);
  }
}

/** Forgets every picture, upload and note held in memory, as a fresh window would start. */
export function forgetAnswerUploads() {
  fresh++;
  takenBack.clear();
  restored.clear();
  pending.clear();
  pictures.clear();
  tails.clear();
  changed();
}

/**
 * Saves `files` on `host` (this machine when absent) and adds each, as it
 * lands, to the pictures of the answer kept under `key`. They land in the
 * order given, after any given before them, however their saves finish. As
 * with a message's files, none is saved until the launch is committed, so a
 * rolled-back update leaves nothing an earlier build cannot account for.
 */
export function uploadPictures(key: string, files: File[], host: string | undefined) {
  let before = tails.get(key) ?? Promise.resolve();
  const given = stamp(key);
  for (const file of files) {
    const id = crypto.randomUUID();
    const name = file.name || 'pasted.png';
    const mediaType = attachmentMediaType(file);
    const edit = (change: (uploads: readonly Upload[]) => Upload[]) =>
      update(key, (state) => ({ ...state, uploading: change(state.uploading) }));
    edit((uploads) => [...uploads, { id, name, mediaType }]);
    // The picture shows from the file in hand, before the host has it.
    const preview = readPreview(file, mediaType).then(
      (url) => {
        edit((uploads) =>
          uploads.map((entry) => (entry.id === id ? { ...entry, preview: url } : entry)),
        );
        return url;
      },
      (error: unknown) => {
        void report(error);
        return undefined;
      },
    );
    const turn = before;
    const upload = launchCommitted()
      .then(() => saveAttachment(file, { host }))
      .then(async (saved) => {
        await turn;
        const url = await preview;
        if (stamp(key) !== given) return;
        if (url) keepPreview(saved.path, url);
        const held = answerPictures(key);
        if (!held.some((attachment) => attachment.path === saved.path))
          setAnswerPictures(key, [...held, saved]);
      })
      .catch((error: unknown) => {
        // Said in the form the user is filling in.
        if (stamp(key) === given)
          declineUpload(key, `${name} could not be added: ${errorText(error)}`);
      })
      .finally(() => edit((uploads) => uploads.filter((entry) => entry.id !== id)));
    before = Promise.allSettled([turn, upload]);
  }
  const last = before;
  tails.set(key, last);
  void last.then(() => {
    if (tails.get(key) === last) tails.delete(key);
  });
}
