import { useEffect, useState } from 'react';

/** Prompts that make sense in any repository; nothing here reads the project. */
export const starters = [
  {
    title: 'Explain how this project is organised',
    detail: 'A tour of the folders and the main parts. Asks for no edits.',
    prompt:
      'Explain how this project is organised: what it does, the main folders and files, and how the parts fit together. Do not change anything.',
  },
  {
    title: 'Find and fix a failing test',
    detail: 'Runs the tests, then fixes a failure if there is one.',
    prompt:
      'Run the tests. If any fail, find the cause of one and fix it. If they all pass, say so and change nothing.',
  },
  {
    title: 'Review my uncommitted changes',
    detail: 'Reads the working tree’s diff and reports problems. Asks for no edits.',
    prompt:
      'Review my uncommitted changes. List bugs and risks by file and line, most serious first. Do not change anything.',
  },
] as const;

const keys = ['1', '2', '3'];

const focusNowhere = () => !document.activeElement || document.activeElement === document.body;

/**
 * What a thread with no messages shows: three prompts that fill the composer
 * for the user to edit and send. `fill` never sends.
 *
 * Keys 1 to 3 pick one only in the `focused` pane, while the composer is
 * empty and focus is on nothing. With focus in the composer or any other
 * field a digit is text, so a message can start with one.
 */
export function ThreadStarters({
  cwd,
  draft,
  fill,
  focused,
  locked,
}: {
  cwd: string;
  draft: string;
  fill(prompt: string): void;
  focused: boolean;
  /** The composer takes no input now. */
  locked: boolean;
}) {
  const empty = !draft.trim();
  const armed = focused && !locked && empty;
  // The key hints show only while the keys work.
  const [nowhere, setNowhere] = useState(focusNowhere);
  useEffect(() => {
    const entered = () => setNowhere(false);
    const left = (event: FocusEvent) => setNowhere(!event.relatedTarget);
    document.addEventListener('focusin', entered);
    document.addEventListener('focusout', left);
    return () => {
      document.removeEventListener('focusin', entered);
      document.removeEventListener('focusout', left);
    };
  }, []);
  useEffect(() => {
    if (!armed) return;
    const pick = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || !focusNowhere()) return;
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      const starter = starters[keys.indexOf(event.key)];
      if (!starter) return;
      event.preventDefault();
      fill(starter.prompt);
    };
    document.addEventListener('keydown', pick);
    return () => document.removeEventListener('keydown', pick);
  }, [armed, fill]);
  const byKey = armed && nowhere;
  // A starter replaces an untouched starter, never text the user wrote.
  const replaceable = empty || starters.some(({ prompt }) => prompt === draft);
  const folder = cwd.split('/').filter(Boolean).at(-1) ?? cwd;
  return (
    <section className="thread-starters" aria-label="Starter prompts">
      <h2>What should the agent do?</h2>
      <p>
        This thread works in <code title={cwd}>{folder}</code>. Start from one of these, or write
        your own.
      </p>
      <ul>
        {starters.map((starter, index) => (
          <li key={starter.title}>
            <button
              type="button"
              disabled={locked || !replaceable}
              onClick={() => {
                fill(starter.prompt);
              }}
            >
              <strong>{starter.title}</strong>
              <span>{starter.detail}</span>
              {byKey && <kbd>{keys[index]}</kbd>}
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}
