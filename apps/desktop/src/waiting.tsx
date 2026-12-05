/**
 * Whether the user is partway through typing something: the focus is in a
 * text field that holds text. What then starts waiting on them leaves the
 * field and the keyboard alone, so a key meant for the draft answers nothing.
 */
export function midDraft(): boolean {
  const active = document.activeElement;
  return (
    (active instanceof HTMLTextAreaElement || active instanceof HTMLInputElement) &&
    active.value !== ''
  );
}

/** What the composer's Stop does, for a panel that takes the composer's place. */
export interface StopControl {
  /** Asks to stop the thread, as the composer's Stop button does. */
  request(): void;
  /** A stop is under way. */
  stopping: boolean;
}

/** The composer's Stop, shown where the composer is not. */
export function WaitingStop({ stop }: { stop: StopControl }) {
  return (
    <button
      type="button"
      className="waiting-stop"
      aria-label="Stop"
      aria-busy={stop.stopping}
      title="Stop: kill the thread, or the thread and its tools"
      disabled={stop.stopping}
      onClick={() => {
        stop.request();
      }}
    >
      {stop.stopping ? 'Stopping…' : 'Stop'}
    </button>
  );
}
