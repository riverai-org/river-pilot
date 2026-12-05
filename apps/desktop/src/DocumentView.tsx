import { useCallback, useState } from 'react';
import type { EditorCommands } from './editorCommands';

/**
 * How a Markdown document shows: rendered, rendered with the Markdown under
 * the cursor editable as source, or as source alone.
 */
export type DocumentMode = 'preview' | 'live' | 'editor';

/** How long live preview waits after the last edit before it saves. */
export const autosaveDelay = 800;

const modes: { mode: DocumentMode; label: string; action: string; title: string }[] = [
  {
    mode: 'preview',
    label: 'Preview',
    action: 'Open preview',
    title: 'Read the rendered document',
  },
  {
    mode: 'live',
    label: 'Live',
    action: 'Open live preview',
    title: 'Edit the rendered document; the Markdown under the cursor shows as source',
  },
  { mode: 'editor', label: 'Editor', action: 'Open editor', title: 'Edit the Markdown source' },
];

function storedMode(value: string | null): DocumentMode | undefined {
  return modes.find((entry) => entry.mode === value)?.mode;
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

/** A view chosen on the view switch or from the tab's menu. */
function chooseMode(onChange: (mode: DocumentMode) => void, mode: DocumentMode) {
  onChange(mode);
}

/** The view switch's modes; `live` is false where no live preview exists, as for HTML. */
function available(live: boolean) {
  return modes.filter((entry) => live || entry.mode !== 'live');
}

export function DocumentViewSwitch({
  mode,
  onChange,
  live = true,
}: {
  mode: DocumentMode;
  onChange(mode: DocumentMode): void;
  live?: boolean;
}) {
  return (
    <div className="document-view-switch" role="group" aria-label="Document view">
      {available(live).map((entry) => (
        <button
          key={entry.mode}
          type="button"
          title={entry.title}
          aria-pressed={entry.mode === mode}
          onClick={() => chooseMode(onChange, entry.mode)}
        >
          {entry.label}
        </button>
      ))}
    </div>
  );
}

/** Tab menu actions that open each view other than the current one. */
export function documentViewActions(
  mode: DocumentMode,
  onChange: (mode: DocumentMode) => void,
  live = true,
): EditorCommands['actions'] {
  return available(live)
    .filter((entry) => entry.mode !== mode)
    .map((entry) => ({
      label: entry.action,
      run: () => chooseMode(onChange, entry.mode),
    }));
}
