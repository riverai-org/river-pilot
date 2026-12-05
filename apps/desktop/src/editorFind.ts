/** Query and matching options transferred when handing pending DOM find off to an editor. */
export interface EditorFindInitial {
  query: string;
  matchCase: boolean;
  regex: boolean;
}

const editors = new WeakMap<HTMLElement, (initial?: EditorFindInitial) => boolean>();

/** Registers an editor DOM root so workspace Find can open its search panel synchronously. */
export function registerEditorFind(
  dom: HTMLElement,
  open: (initial?: EditorFindInitial) => boolean,
): () => void {
  editors.set(dom, open);
  return () => {
    if (editors.get(dom) === open) editors.delete(dom);
  };
}

/** The visible CodeMirror editor inside `panel`, if any. */
export function visibleEditorIn(panel: Element): HTMLElement | null {
  for (const editor of panel.querySelectorAll<HTMLElement>('.cm-editor')) {
    if (!editor.closest('[hidden]')) return editor;
  }
  return null;
}

/** Opens the search panel of a registered editor DOM root and focuses its search field. */
export function openEditorFind(editor: HTMLElement, initial?: EditorFindInitial): boolean {
  const open = editors.get(editor);
  if (!open || !open(initial)) return false;
  const input = editor.querySelector<HTMLInputElement>('.cm-search input[main-field="true"]');
  if (input) {
    input.focus();
    if (initial?.query) input.setSelectionRange(input.value.length, input.value.length);
    else input.select();
  }
  return true;
}
