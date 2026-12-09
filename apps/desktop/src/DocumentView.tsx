import { useCallback, useState } from 'react';
import type { EditorCommands } from './editorCommands';

/** How a document shows: rendered, following every change, or as source. */
export type DocumentMode = 'preview' | 'editor';

/** A stored view; `live`, which older builds saved, opens as Preview. */
function storedMode(value: string | null): DocumentMode | undefined {
  if (value === 'editor') return 'editor';
  if (value === 'preview' || value === 'live') return 'preview';
  return undefined;
}

export function useDocumentView(key: string, defaultMode: DocumentMode) {
  const [mode, setMode] = useState(() => storedMode(localStorage.getItem(key)) ?? defaultMode);
  const change = useCallback(
    (mode: DocumentMode) => {
      localStorage.setItem(key, mode);
      setMode(mode);
    },
    [key],
  );
  return [mode, change] as const;
}

const views: Record<DocumentMode, { label: string; action: string; title: string }> = {
  preview: { label: 'Preview', action: 'Open preview', title: 'Read the rendered document' },
  editor: { label: 'Editor', action: 'Open editor', title: 'Edit the source' },
};

const other = (mode: DocumentMode): DocumentMode => (mode === 'editor' ? 'preview' : 'editor');

/** One button that switches a document between Preview and Editor. */
export function DocumentViewToggle({
  mode,
  onChange,
}: {
  mode: DocumentMode;
  onChange(mode: DocumentMode): void;
}) {
  const next = views[other(mode)];
  return (
    <button
      type="button"
      className="document-view-toggle"
      aria-label={next.action}
      title={next.title}
      onClick={() => onChange(other(mode))}
    >
      {next.label}
    </button>
  );
}

/** The tab menu's action that opens the view other than the current one. */
export function documentViewActions(
  mode: DocumentMode,
  onChange: (mode: DocumentMode) => void,
): EditorCommands['actions'] {
  return [{ label: views[other(mode)].action, run: () => onChange(other(mode)) }];
}
