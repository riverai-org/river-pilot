import { EditorView } from '@codemirror/view';
import { LanguageDescription, syntaxHighlighting } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import { markdown, markdownLanguage } from '@codemirror/lang-markdown';
import { syntaxHighlighter } from './syntaxHighlighting';
import { defaultConfig } from './types';
import { defaultEditorFont } from './editorFont';

export const editorTheme = [
  EditorView.cspNonce.compute(
    [],
    () => globalThis.document?.querySelector<HTMLStyleElement>('style[nonce]')?.nonce ?? '',
  ),
  syntaxHighlighting(syntaxHighlighter),
  EditorView.theme({
    '&': { height: '100%', color: 'var(--text)', backgroundColor: 'var(--canvas)' },
    '.cm-gutters': { color: 'var(--muted)', backgroundColor: 'var(--canvas)', border: 'none' },
    '.cm-activeLine, .cm-activeLineGutter': { backgroundColor: 'var(--surface)' },
    '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--text)' },
    '&.cm-focused .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection': {
      backgroundColor: 'var(--selected)',
    },
    '.cm-searchMatch': { backgroundColor: 'var(--selected)' },
    '.cm-tooltip, .cm-panels': {
      color: 'var(--text)',
      backgroundColor: 'var(--panel)',
      borderColor: 'var(--border)',
    },
    '.cm-tooltip-autocomplete > ul > li[aria-selected]': {
      color: 'var(--text)',
      backgroundColor: 'var(--selected)',
    },
    '.cm-scroller': {
      overflow: 'auto',
      fontFamily: `var(--editor-font-family, ${defaultEditorFont})`,
      fontSize: `var(--editor-font-size, ${defaultConfig.editor.fontSize}px)`,
      lineHeight: `var(--editor-line-height, ${defaultConfig.editor.lineHeight})`,
    },
    '.cm-content': { padding: '0' },
    '.cm-line': { padding: '0' },
    '&.cm-focused': { outline: 'none' },
  }),
];

export function editorLanguage(path: string) {
  const language = LanguageDescription.matchFilename(languages, path);
  if (language?.name === 'Markdown')
    return Promise.resolve(markdown({ base: markdownLanguage, codeLanguages: languages }));
  return language?.load();
}
