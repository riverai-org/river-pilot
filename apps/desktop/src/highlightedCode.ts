/** A run of code in one color; `className` is its token class, absent for plain text. */
export interface CodeRun {
  text: string;
  className?: string;
}

/** `text` split into colored runs, or `undefined` for a language with no highlighter. */
export async function highlightedCode(
  text: string,
  language: string,
): Promise<CodeRun[] | undefined> {
  // Loaded with the first highlighted block, to keep the grammars off startup.
  const [{ LanguageDescription }, { languages }, { highlightCode }, { syntaxHighlighter }] =
    await Promise.all([
      import('@codemirror/language'),
      import('@codemirror/language-data'),
      import('@lezer/highlight'),
      import('./syntaxHighlighting'),
    ]);
  const support = await LanguageDescription.matchLanguageName(languages, language, false)?.load();
  if (!support) return undefined;
  const runs: CodeRun[] = [];
  highlightCode(
    text,
    support.language.parser.parse(text),
    syntaxHighlighter,
    (value, className) => runs.push(className ? { text: value, className } : { text: value }),
    () => runs.push({ text: '\n' }),
  );
  return runs;
}
