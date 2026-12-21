import { useContext, useState } from 'react';
import { act } from './api';
import { KeyConfig, imeKey, insertNewline } from './keys';
import { MentionTextarea } from './MentionTextarea';
import { resolveMessageKey, sendMessageMode } from './sendMessage';
import { plainText } from './threadMentions';
import {
  canonicalLinks,
  landingOf,
  newlyLinked,
  relinkFiles,
  sameContent,
  uploadsLinked,
  withoutUploads,
  withSettledUploads,
} from './attachmentReferences';
import { findLinkedFile } from './linkedFiles';
import { ChatTextDirection, chatDir } from './chatTypography';
import type { PendingSend } from './outbox';
import type { Action, Attachment, QueuedMessage, Thread } from './types';

/** A message as an edit leaves it. */
interface Edited {
  prompt: string;
  attachments: Attachment[];
}

/**
 * The last change sent for each message: an edit, Send now, or Delete. The
 * host runs calls concurrently, so each change waits for the one before it,
 * across remounts.
 */
const chains = new Map<string, Promise<unknown>>();

/**
 * One message sent after the turn. Its thread and file links read as their
 * labels, and edit as chips as in the composer. Edit changes it in place on
 * the host, which keeps the only durable copy, so an edit can never send it
 * twice. The editor opens and closes on the click; a refusal reopens it as it was.
 * Send now hands it to the thread at once, the way Enter sends a message:
 * it joins a running turn at the next model call, or starts a turn on an
 * idle or stopped thread. Delete drops it.
 */
export function AfterTurnRow({
  thread,
  message,
  held,
  fail,
  takeFocus = true,
}: {
  thread: Pick<Thread, 'id' | 'host'>;
  message: PendingSend;
  /** The host's copy; absent until the host has accepted the message. */
  held?: QueuedMessage;
  fail(error: unknown): void;
  /** Whether an opening editor takes the keyboard: not in a split's unfocused pane. */
  takeFocus?: boolean;
}) {
  const keys = useContext(KeyConfig);
  const direction = useContext(ChatTextDirection);
  const sendMode = sendMessageMode.use();
  const [editing, setEditing] = useState<boolean>();
  const [draft, setDraft] = useState(message.item.text);
  // A save on its way, which may yet be refused: its text and the files it leaves.
  const [saved, setSaved] = useState<Edited>();
  const [leaving, setLeaving] = useState<'sending' | 'deleting'>();
  const hostEditing = held?.state === 'editing';
  if (editing !== undefined && editing === hostEditing) setEditing(undefined);
  if (saved !== undefined && saved.prompt === message.item.text) setSaved(undefined);
  const open = editing ?? hostEditing;
  const text = saved?.prompt ?? message.item.text;
  const summary = plainText(text);
  const hostFiles = held?.attachments ?? message.item.attachments ?? [];
  const files = saved?.attachments ?? hostFiles;
  const request = message.item.id;
  const threadId = thread.id;
  // Each change is sent once the one before it settles; one built when its
  // turn comes waits there for the files its links bring.
  const change = (
    action: Action | (() => Promise<Action>),
    revert: () => void,
    settled?: () => void,
  ) => {
    const next = (chains.get(request) ?? Promise.resolve())
      .then(async () => act(typeof action === 'function' ? await action() : action))
      .catch((error: unknown) => {
        revert();
        fail(error);
      })
      .finally(() => {
        settled?.();
        if (chains.get(request) === next) chains.delete(request);
      });
    chains.set(request, next);
  };
  const edit = (editing: boolean, revert: () => void, edited?: Edited) =>
    change(
      async () => ({
        action: 'edit_queued',
        id: threadId,
        request,
        ...(edited && (await carried(edited))),
        editing,
      }),
      revert,
    );
  // The message an edit of the shown text leaves: one that removed a file's
  // last link takes the file out.
  const afterEdit = (prompt: string): Edited => ({
    prompt,
    attachments: relinkFiles(files, text, prompt),
  });
  // The message as it goes to the host: with every file its links name,
  // found on the thread's host as for a message pasted from elsewhere, even
  // one an earlier save is still finding, and each link naming the file it
  // carries. A chip of a file still uploading for another message waits for
  // it; one that never lands goes. A file that cannot be found is reported
  // and left out.
  const complete = async (edited: Edited): Promise<Edited> => {
    await Promise.all(uploadsLinked(edited.prompt).map((id) => landingOf(id)));
    const prompt = withoutUploads(withSettledUploads(edited.prompt, 0).text);
    let attachments = edited.attachments;
    for (const found of await Promise.allSettled(
      newlyLinked(attachments, '', prompt).map((linked) => findLinkedFile(linked, thread)),
    )) {
      if (found.status === 'rejected') fail(found.reason);
      else if (!attachments.some((file) => sameContent(file.path, found.value.file.path)))
        attachments = [...attachments, found.value.file];
    }
    const done = { prompt: canonicalLinks(prompt, attachments), attachments };
    setSaved((current) => (current === edited ? done : current));
    return done;
  };
  // What a call carries: the text with its whole list of files, which
  // replace the host's together. The host's copy may not show an earlier
  // save still on its way, so a list the same as that copy is sent too.
  const carried = async (given: Edited) => {
    const { prompt, attachments } = await complete(given);
    return { prompt, attachments };
  };
  const start = () => {
    setDraft(text);
    setEditing(true);
    edit(true, () => setEditing(undefined));
  };
  const save = () => {
    if (!draft.trim()) return;
    const edited = afterEdit(draft);
    setSaved(edited);
    setEditing(false);
    edit(
      false,
      () => {
        setSaved(undefined);
        setEditing(true);
      },
      edited,
    );
  };
  const cancel = () => {
    setEditing(false);
    edit(false, () => setEditing(true));
  };
  const sendNow = () => {
    if (open && !draft.trim()) return;
    // The message shown is what goes: the editor's draft, or a save still on
    // its way, which may yet be refused, with the files each leaves.
    const edited = open ? afterEdit(draft) : saved;
    if (edited) setSaved(edited);
    setEditing(false);
    setLeaving('sending');
    // A delivery the thread refuses leaves the message queued: the host's
    // copy shows it again once the call settles, whatever its outcome.
    change(
      async () => ({
        action: 'send_queued',
        id: threadId,
        request,
        delivery: 'steer',
        ...(edited && (await carried(edited))),
      }),
      () => {
        setSaved(undefined);
        if (edited) setEditing(true);
      },
      () => setLeaving(undefined),
    );
  };
  const remove = () => {
    setLeaving('deleting');
    change({ action: 'delete_queued', id: threadId, request }, () => setLeaving(undefined));
  };
  if (leaving === 'deleting') return null;
  const actionable = held !== undefined && held.state !== 'sending' && leaving === undefined;
  const sendButton = (
    <button
      aria-label="Send message now"
      title="Send now, without waiting for the turn to end"
      disabled={open && !draft.trim()}
      onClick={() => {
        sendNow();
      }}
    >
      Send now
    </button>
  );
  return (
    <li data-after-turn-id={request}>
      <span className="after-turn-label">After this turn</span>
      {open && leaving === undefined ? (
        <>
          <MentionTextarea
            aria-label="Message sent after this turn"
            value={draft}
            rows={2}
            autoFocus={takeFocus}
            onChange={(text) => setDraft(text)}
            onKeyDown={(event) => {
              if (imeKey(event.nativeEvent)) return;
              if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                cancel();
                return;
              }
              const action = resolveMessageKey(
                keys,
                sendMode,
                event.currentTarget.value,
                event.nativeEvent,
              );
              if (action === 'send') {
                event.preventDefault();
                event.stopPropagation();
                save();
              } else if (action === 'newline') {
                event.stopPropagation();
                insertNewline(event);
              }
            }}
          />
          <button
            disabled={!draft.trim()}
            onClick={() => {
              save();
            }}
          >
            Save
          </button>
          {held && sendButton}
          <button onClick={cancel}>Cancel</button>
        </>
      ) : (
        <>
          <span className="after-turn-text" dir={summary ? chatDir(direction) : undefined}>
            {summary || files.map((file) => file.name).join(', ')}
          </span>
          {actionable && (
            <>
              <button
                aria-label="Edit message sent after this turn"
                onClick={() => {
                  start();
                }}
              >
                Edit
              </button>
              {sendButton}
              <button
                aria-label="Delete message sent after this turn"
                onClick={() => {
                  remove();
                }}
              >
                Delete
              </button>
            </>
          )}
          {leaving === 'sending' && <span role="status">Sending…</span>}
        </>
      )}
    </li>
  );
}
