import { useRef, useState } from 'react';
import { useGrowWithText } from './composerAssist';

/**
 * Starts a thread with `prompt` as its first message. Creating the thread
 * opens it, which closes the box the prompt was typed in, so a send that
 * fails afterwards leaves the prompt in the new thread's own message box.
 * Resolves false when no thread was made, so the box keeps the text.
 */
export async function startThreadWith(
  prompt: string,
  steps: {
    create(): Promise<string | undefined>;
    send(threadId: string, prompt: string): Promise<unknown>;
    keep(threadId: string, prompt: string): void;
  },
): Promise<boolean> {
  const threadId = await steps.create();
  if (!threadId) return false;
  try {
    await steps.send(threadId, prompt);
  } catch (error) {
    steps.keep(threadId, prompt);
    throw error;
  }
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
}: {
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
        aria-label="Message"
        placeholder="Tell your agent what to do…"
        rows={1}
        autoFocus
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
