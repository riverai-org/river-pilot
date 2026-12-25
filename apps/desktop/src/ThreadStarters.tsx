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

/**
 * What a thread with no messages shows: three prompts that fill the composer
 * for the user to edit and send. `fill` never sends. They are clicked, never
 * picked by a key: a digit is always text.
 */
export function ThreadStarters({
  cwd,
  draft,
  fill,
  locked,
}: {
  cwd: string;
  draft: string;
  fill(prompt: string): void;
  /** The composer takes no input now. */
  locked: boolean;
}) {
  const empty = !draft.trim();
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
        {starters.map((starter) => (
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
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}
