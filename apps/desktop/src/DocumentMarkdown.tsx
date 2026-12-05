import { memo, startTransition, useEffect, useEffectEvent, useLayoutEffect, useState } from 'react';
import type { Root } from 'hast';
import { Markdown } from './Markdown';
import { cachedDocumentMarkdown, parseDocumentMarkdown } from './markdownParser';

export const DocumentMarkdown = memo(function DocumentMarkdown({
  text,
  cwd,
  host,
  openDocument,
  onReady,
}: {
  text: string;
  cwd?: string;
  /** The host the document is on; `null` for this machine; absent to take the surface's `FileHost`. */
  host?: string | null;
  openDocument?(path: string): void;
  onReady?(text: string): void;
}) {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<
    | {
        text: string;
        attempt: number;
        tree?: Root;
        error?: string;
      }
    | undefined
  >(() => {
    const tree = cachedDocumentMarkdown(text);
    return tree ? { text, attempt: 0, tree } : undefined;
  });
  useEffect(() => {
    let active = true;
    void parseDocumentMarkdown(text, () => active).then(
      (tree) => {
        if (active && tree) startTransition(() => setResult({ text, attempt, tree }));
      },
      (error: unknown) => {
        if (active)
          setResult((previous) => ({ text, attempt, tree: previous?.tree, error: String(error) }));
      },
    );
    return () => {
      active = false;
    };
  }, [text, attempt]);
  const ready = useEffectEvent((text: string) => onReady?.(text));
  useLayoutEffect(() => {
    if (result?.tree && !result.error) ready(result.text);
  }, [result]);
  const current = result?.text === text && result.attempt === attempt;
  return (
    <div aria-busy={!current}>
      {!current && (
        <p role="status">{result?.tree ? 'Updating preview…' : 'Rendering document…'}</p>
      )}
      {current && result.error && (
        <p role="alert">
          Could not render Markdown: {result.error}{' '}
          <button onClick={() => setAttempt((value) => value + 1)}>Retry</button>
        </p>
      )}
      {result?.tree && (
        <Markdown
          text={result.text}
          tree={result.tree}
          cwd={cwd}
          host={host}
          openDocument={openDocument}
        />
      )}
    </div>
  );
});
