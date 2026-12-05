import { createContext, useContext, useEffect, useRef, type RefObject } from 'react';
import type { EditorView } from '@codemirror/view';
import { defaultConfig } from './types';
import { useEditorFont } from './editorFont';

export const EditorTypography = createContext(defaultConfig.editor);

export function useEditorTypography(view: RefObject<EditorView | null>) {
  const { fontSize, lineHeight } = useContext(EditorTypography);
  const font = useEditorFont();
  const previousFont = useRef(font);
  useEffect(() => {
    const editor = view.current;
    if (!editor) return;
    if (previousFont.current !== font) {
      // A family can change character widths without changing line heights.
      // requestMeasure alone leaves CodeMirror's cached font metrics stale.
      const scroll = editor.scrollSnapshot();
      editor.setState(editor.state);
      editor.dispatch({ effects: scroll });
      previousFont.current = font;
    } else {
      editor.requestMeasure();
    }
  }, [fontSize, lineHeight, font, view]);
}
