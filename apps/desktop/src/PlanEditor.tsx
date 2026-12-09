import { useEffect, useEffectEvent, useRef, useState } from 'react';
import { basicSetup, EditorView } from 'codemirror';
import { SearchQuery, openSearchPanel, setSearchQuery } from '@codemirror/search';
import { placeholder as emptyText } from '@codemirror/view';
import { Compartment } from '@codemirror/state';
import { markdown, markdownLanguage } from '@codemirror/lang-markdown';
import { languages } from '@codemirror/language-data';
import { registerEditorFind } from './editorFind';
import { editorTheme } from './editorTheme';
import { useEditorTypography } from './editorTypography';

export default function PlanEditor({
  initialValue,
  onChange,
  label = 'Plan Markdown',
  placeholder,
}: {
  initialValue: string;
  label?: string;
  onChange(text: string): void;
  /** Shown while the document is empty. */
  placeholder?: string;
}) {
  const parent = useRef<HTMLDivElement>(null);
  const [initial] = useState(initialValue);
  const changed = useEffectEvent(onChange);
  const view = useRef<EditorView | null>(null);
  useEditorTypography(view);
  const replacing = useRef(false);
  const [labelCompartment] = useState(() => new Compartment());
  const labelExtension = useEffectEvent(() =>
    EditorView.contentAttributes.of({ 'aria-label': label }),
  );
  const [initialPlaceholder] = useState(placeholder);
  useEffect(() => {
    const editor = new EditorView({
      parent: parent.current!,
      doc: initial,
      extensions: [
        basicSetup,
        markdown({ base: markdownLanguage, codeLanguages: languages }),
        editorTheme,
        EditorView.lineWrapping,
        labelCompartment.of(labelExtension()),
        EditorView.updateListener.of((update) => {
          if (update.docChanged && !replacing.current) changed(update.state.doc.toString());
        }),
        initialPlaceholder ? emptyText(initialPlaceholder) : [],
      ],
    });
    view.current = editor;
    const unregisterFind = registerEditorFind(editor.dom, (initial) => {
      if (!openSearchPanel(editor)) return false;
      if (initial && (initial.query || initial.matchCase || initial.regex)) {
        editor.dispatch({
          effects: setSearchQuery.of(
            new SearchQuery({
              search: initial.query,
              caseSensitive: initial.matchCase,
              regexp: initial.regex,
            }),
          ),
        });
      }
      return true;
    });
    return () => {
      unregisterFind();
      view.current = null;
      editor.destroy();
    };
  }, [initial, initialPlaceholder, labelCompartment]);
  useEffect(() => {
    view.current?.dispatch({
      effects: labelCompartment.reconfigure(
        EditorView.contentAttributes.of({ 'aria-label': label }),
      ),
    });
  }, [label, labelCompartment]);
  useEffect(() => {
    const editor = view.current;
    if (!editor || editor.state.doc.toString() === initialValue) return;
    replacing.current = true;
    editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: initialValue } });
    replacing.current = false;
  }, [initialValue]);
  return <div className="plan-editor" ref={parent} />;
}
