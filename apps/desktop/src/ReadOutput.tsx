import { useEffect, useState, type ReactNode } from 'react';

export function ReadOutput({ path, text }: { path: string; text: string }) {
  const [result, setResult] = useState<{
    path: string;
    text: string;
    content?: ReactNode[];
    error?: string;
  }>();
  useEffect(() => {
    let active = true;
    void Promise.all([
      import('./editorTheme'),
      import('@lezer/highlight'),
      import('./syntaxHighlighting'),
    ])
      .then(async ([{ editorLanguage }, { highlightCode }, { syntaxHighlighter }]) => {
        const support = await editorLanguage(path);
        if (!active || !support) return;
        const lines = text.split('\n').map((line) => {
          const prefix = /^\d+\|/.exec(line)?.[0];
          return { prefix: prefix ?? line, code: prefix ? line.slice(prefix.length) : '' };
        });
        const code = lines.map((line) => line.code).join('\n');
        const content: ReactNode[] = [lines[0].prefix];
        let line = 0;
        highlightCode(
          code,
          support.language.parser.parse(code),
          syntaxHighlighter,
          (value, className) =>
            content.push(
              className ? (
                <span key={content.length} className={className}>
                  {value}
                </span>
              ) : (
                value
              ),
            ),
          () => content.push('\n', lines[++line].prefix),
        );
        setResult({ path, text, content });
      })
      .catch((error: unknown) => {
        if (active)
          setResult({ path, text, error: `Could not highlight ${path}: ${String(error)}` });
      });
    return () => {
      active = false;
    };
  }, [path, text]);
  const current = result?.path === path && result.text === text ? result : undefined;
  return (
    <>
      <pre className="read-output">{current?.content ?? text}</pre>
      {current?.error && <span role="alert">{current.error}</span>}
    </>
  );
}
