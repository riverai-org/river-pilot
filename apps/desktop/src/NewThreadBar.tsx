import { useRef, useState } from 'react';
import { chatDir, type ChatDirectionMode } from './chatTypography';
import { useGrowWithText } from './composerAssist';
import {
  cachedComposerDraft,
  clearSent,
  seedComposerDraft,
  sendRev,
  type ComposerDraft,
} from './composerDrafts';
import { oneSendAtATime, submissionSettled, submittingNow, uploading } from './outbox';
import type { Thread } from './types';

/**
 * Starts a thread with `prompt` as its first message. Creating the thread
 * opens it, which closes the box the prompt was typed in, so a send that
 * fails afterwards leaves the prompt in the new thread's own message box.
 * Resolves false when no thread was made, so the box keeps the text.
 */
export async function startThreadWith(
  prompt: string,
  steps: {
    create(): Promise<Pick<Thread, 'id' | 'model' | 'host'> | undefined>;
    /** False keeps the message in the composer for an explicit send. */
    prepare(thread: Pick<Thread, 'id' | 'model' | 'host'>): Promise<boolean>;
    send(threadId: string, prompt: string, clearedRev: number): Promise<unknown>;
  },
): Promise<boolean> {
  const thread = await steps.create();
  if (!thread) return false;
  const { id } = thread;
  // Send on the provisional row may still be saving its own message. Let
  // it clear that draft before merging anything the composer still holds.
  while (submittingNow(id)) await submissionSettled(id);
  // Keep the prompt safe while delegation and availability are pending. As
  // with a typed send, the outbox clears only the draft it actually took.
  const current = cachedComposerDraft(id);
  if (current?.firstSend) return true;
  const draft: ComposerDraft = {
    text: current?.text ? `${prompt}\n${current.text}` : prompt,
    attachments: current?.attachments ?? [],
    firstSend: { model: thread.model, delivery: 'steer' },
    firstRoute: current?.firstRoute,
  };
  seedComposerDraft(id, draft);
  const rev = sendRev();
  await oneSendAtATime(id, async () => {
    if (!(await steps.prepare(thread))) return;
    // The provisional row was editable before creation finished. Never
    // include those edits or later changes in the automatic submission.
    // Pending pictures have no link in the text until they land.
    if (
      current?.text ||
      draft.attachments.length ||
      uploading(id) ||
      cachedComposerDraft(id) !== draft
    )
      return;
    await steps.send(id, prompt, rev);
    clearSent(id, draft, rev);
  });
  return true;
}

/**
 * The window with no thread open: a message box that starts one. The text
 * stays in the box until the thread exists, so a start that needs a project
 * chosen first, or fails, loses nothing.
 */
export function NewThreadBar({
  start,
  fail,
  autoFocus = true,
  direction = 'ltr',
}: {
  autoFocus?: boolean;
  direction?: ChatDirectionMode;
  /** Starts a thread with `prompt` as its first message; false when no thread was started. */
  start(prompt: string): Promise<boolean>;
  fail(error: unknown): void;
}) {
  const [text, setText] = useState('');
  const [starting, setStarting] = useState(false);
  const box = useRef<HTMLTextAreaElement>(null);
  useGrowWithText(box, text);
  const send = () => {
    if (!text.trim() || starting) return;
    setStarting(true);
    start(text)
      .then((started) => started && setText(''))
      .catch(fail)
      .finally(() => setStarting(false));
  };
  return (
    <form
      className="composer new-thread-bar"
      aria-label="New thread"
      onSubmit={(e) => {
        e.preventDefault();
        send();
      }}
    >
      <textarea
        ref={box}
        dir={chatDir(direction)}
        aria-label="Message"
        placeholder="Tell your agent what to do…"
        rows={1}
        autoFocus={autoFocus}
        value={text}
        readOnly={starting}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== 'Enter' || e.shiftKey || e.altKey || e.nativeEvent.isComposing) return;
          e.preventDefault();
          send();
        }}
      />
      <div className="composer-footer">
        <button
          type="submit"
          className="send round"
          aria-label="Send"
          title="Start a thread with this message"
          disabled={!text.trim() || starting}
        >
          <svg viewBox="0 0 12 12" width="12" height="12" aria-hidden="true">
            <path
              d="M6 10V2.5M2.8 5.7 6 2.5l3.2 3.2"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.6"
              strokeLinecap="round"
              strokeLinejoin="round"
            />
          </svg>
        </button>
      </div>
    </form>
  );
}
