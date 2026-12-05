import { useEffect, useRef, useState } from 'react';
import { workflow } from './api';
import { useAfterConfirmed } from './afterConfirmed';
import { actionFailure } from './provisional';
import { useEscape } from './hooks';
import { localDateTime, sleepDeadline, sleepPreset } from './threadSleep';
import type { Thread } from './types';

export function ThreadSleep({ thread, close }: { thread: Thread; close(): void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [until, setUntil] = useState(() => localDateTime(sleepPreset('tomorrow')));
  const preset = (when: Parameters<typeof sleepPreset>[0]) => {
    setUntil(localDateTime(sleepPreset(when)));
  };
  const [reminder, setReminder] = useState(thread.title);
  /** Sent and under way: the dialog waits for it. Before, while `waiting`, it can still be dismissed. */
  const [saving, setSaving] = useState(false);
  const { waiting, run } = useAfterConfirmed();
  const [error, setError] = useState('');
  const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  useEscape(!saving, close);
  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);

  return (
    <dialog
      className="modal thread-sleep-dialog"
      ref={dialog}
      aria-labelledby="sleep-title"
      aria-describedby="sleep-description"
      aria-busy={saving || waiting}
      onClick={(event) => {
        if (saving || event.target !== event.currentTarget) return;
        const box = event.currentTarget.getBoundingClientRect();
        if (
          event.clientX < box.left ||
          event.clientX > box.right ||
          event.clientY < box.top ||
          event.clientY > box.bottom
        )
          close();
      }}
      onCancel={(event) => {
        event.preventDefault();
        if (!saving) close();
      }}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (saving || waiting) return;
          setError('');
          let deadline: string;
          try {
            deadline = sleepDeadline(until);
          } catch (error) {
            setError(String(error));
            return;
          }
          // A thread still being created sleeps once its host has it.
          void run([thread.id], async () => {
            setSaving(true);
            try {
              await workflow(thread.id, 'sleep_thread', {
                until: deadline,
                reminder: reminder.trim(),
              });
            } finally {
              setSaving(false);
            }
          })
            .then((ran) => {
              if (ran) close();
            })
            .catch((error) => setError(actionFailure(error)));
        }}
      >
        <h2 id="sleep-title">Sleep thread</h2>
        <p className="sleep-thread-title">{thread.title}</p>
        <p id="sleep-description">
          Keep this thread here. At the wake time, show an unread reminder without running the
          agent.
        </p>
        <fieldset disabled={saving || waiting}>
          <div className="sleep-presets">
            <button type="button" onClick={() => preset('hour')}>
              In 1 hour
            </button>
            <button type="button" onClick={() => preset('tomorrow')}>
              Tomorrow, 9 AM
            </button>
            <button type="button" onClick={() => preset('week')}>
              In a week
            </button>
          </div>
          <label>
            Wake time
            <input
              type="datetime-local"
              required
              autoFocus
              value={until}
              onChange={(event) => setUntil(event.target.value)}
            />
          </label>
          <p className="sleep-timezone">Local time · {timezone}</p>
          <label>
            Reminder
            <textarea
              required
              maxLength={2000}
              rows={3}
              value={reminder}
              onChange={(event) => setReminder(event.target.value)}
            />
          </label>
        </fieldset>
        {error && <p role="alert">{error}</p>}
        <div className="sleep-actions">
          <button type="button" disabled={saving} onClick={close}>
            Cancel
          </button>
          <button
            className="primary"
            type="submit"
            disabled={saving || waiting || !reminder.trim()}
          >
            {saving ? 'Saving…' : waiting ? 'Waiting for the new thread…' : 'Sleep'}
          </button>
        </div>
      </form>
    </dialog>
  );
}
