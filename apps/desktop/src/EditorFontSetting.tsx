import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { editorFontFamily, setEditorFont, useEditorFont } from './editorFont';

export function EditorFontSetting({ fail }: { fail(error: unknown): void }) {
  const font = useEditorFont();
  const [families, setFamilies] = useState<string[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let active = true;
    void invoke<string[]>('installed_font_families').then(
      (fonts) => {
        if (!active) return;
        setFamilies(fonts);
        setLoading(false);
      },
      () => {
        if (!active) return;
        setError('Could not load installed fonts. Try again.');
        setLoading(false);
      },
    );
    return () => {
      active = false;
    };
  }, [attempt]);
  return (
    <>
      <label>
        <span>Editor font</span>
        <select
          aria-label="Editor font"
          aria-describedby="editor-font-description"
          value={font}
          onChange={(event) => {
            try {
              setEditorFont(event.target.value);
            } catch (error) {
              fail(error);
            }
          }}
        >
          <option value="">Default (system monospace)</option>
          {font && !families.includes(font) && <option value={font}>{font}</option>}
          {families.map((family) => (
            <option key={family} value={family}>
              {family}
            </option>
          ))}
        </select>
      </label>
      <p className="muted" id="editor-font-description">
        Fonts installed on this computer. Saved on this device; applies immediately.
      </p>
      {loading && <p role="status">Loading installed fonts…</p>}
      {error && (
        <p role="alert">
          {error}{' '}
          <button
            type="button"
            onClick={() => {
              setError('');
              setLoading(true);
              setAttempt((value) => value + 1);
            }}
          >
            Retry fonts
          </button>
        </p>
      )}
      <p
        className="editor-font-preview"
        style={{ fontFamily: editorFontFamily(font) }}
        aria-label="Editor font preview"
      >
        {'const greeting = "Hello, world!"; // 0O 1Il {} []'}
      </p>
    </>
  );
}
