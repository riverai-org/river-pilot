import { useEffect, useState } from 'react';
import { act, backend } from './api';
import { imeKey } from './keys';
import type { Config } from './types';

type Location = Config['worktrees']['location'];

export function WorktreeSettings({ current }: { current: Config['worktrees'] }) {
  const [location, setLocation] = useState(current.location);
  const [directory, setDirectory] = useState(current.directory);
  const [managed, setManaged] = useState('');
  const [pathError, setPathError] = useState('');
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    void backend<string>('worktree_directory', {})
      .then(setManaged)
      .catch((error) => setPathError(String(error)));
  }, []);

  async function save(location: Location, directory: string) {
    directory = directory.trim();
    setError('');
    if (location === current.location && directory === current.directory) return;
    setSaving(true);
    try {
      await act({ action: 'set_config', patch: { worktrees: { location, directory } } });
    } catch (error) {
      setError(String(error));
    } finally {
      setSaving(false);
    }
  }

  return (
    <>
      <label data-search="worktrees.location">
        <span>New worktree location</span>
        <select
          value={location}
          disabled={saving}
          onChange={(event) => {
            const next = event.target.value as Location;
            setLocation(next);
            setError('');
            if (next !== 'custom' || directory.trim()) void save(next, directory);
          }}
        >
          <option value="adjacent">Next to the original project (default)</option>
          <option value="managed" disabled={!managed}>
            {managed || 'Loading worktree directory…'}
          </option>
          <option value="custom">Choose a parent directory</option>
        </select>
      </label>
      {location === 'custom' && (
        <label data-search="worktrees.directory" data-setting-part>
          <span>Worktree parent directory</span>
          <input
            value={directory}
            disabled={saving}
            placeholder="Absolute path to a parent directory"
            onChange={(event) => setDirectory(event.target.value)}
            onBlur={() => void save('custom', directory)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && !imeKey(event.nativeEvent)) event.currentTarget.blur();
            }}
          />
        </label>
      )}
      <p className="muted">Applies to new worktrees. Existing folders stay where they are.</p>
      {saving && <p role="status">Saving worktree location…</p>}
      {pathError && <p role="alert">{pathError}</p>}
      {error && <p role="alert">{error}</p>}
    </>
  );
}
