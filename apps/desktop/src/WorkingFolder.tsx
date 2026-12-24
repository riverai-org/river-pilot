import { useRef, useState } from 'react';
import { openFileDialog } from './fileDialog';
import { act } from './api';

export function WorkingFolder({
  current,
  firstRun = false,
}: {
  current: string;
  firstRun?: boolean;
}) {
  const attachedHost = '';
  const [path, setPath] = useState(current);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const saved = useRef(firstRun ? '' : current);
  const pending = useRef(false);
  const save = async (value = path) => {
    value = value.trim();
    if (pending.current || value === saved.current) return;
    pending.current = true;
    setSaving(true);
    setError('');
    try {
      await act({ action: 'set_config', patch: { defaultWorkspace: value } });
      saved.current = value;
    } catch (error) {
      setError(String(error));
    } finally {
      pending.current = false;
      setSaving(false);
    }
  };
  const field = (
    <label data-search="defaultWorkspace">
      <span>Default working folder</span>
      <input
        aria-label="Default working folder"
        value={path}
        placeholder="/path/to/your/project"
        required
        disabled={saving}
        onChange={(event) => setPath(event.target.value)}
        onBlur={() => {
          if (!firstRun) void save();
        }}
      />
    </label>
  );
  const picker = (
    <button
      type="button"
      disabled={saving || Boolean(attachedHost)}
      title={
        attachedHost
          ? `Type a path on ${attachedHost}; this picker browses this computer`
          : undefined
      }
      onPointerDown={(event) => event.preventDefault()}
      onClick={() => {
        setError('');
        void openFileDialog({
          directory: true,
          multiple: false,
          defaultPath: (firstRun ? current : path) || undefined,
        })
          .then((selected) => {
            if (typeof selected === 'string') setPath(selected);
            // A folder picked in the dialog is the choice. Settings also saves the path as typed.
            if (typeof selected === 'string' || !firstRun)
              void save(typeof selected === 'string' ? selected : path);
          })
          .catch((error: unknown) => setError(String(error)));
      }}
    >
      {firstRun ? 'Choose another folder…' : 'Choose folder…'}
    </button>
  );
  return (
    <form
      className="working-folder"
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      {firstRun ? (
        <div className="row">{picker}</div>
      ) : (
        <>
          <p>
            New threads start here. Threads added to a warp share its workspace. Existing threads
            stay where they are.
          </p>
          {field}
          <div className="row">
            {picker}
            {saving && <span role="status">Saving…</span>}
          </div>
        </>
      )}
      {error && <p role="alert">{error}</p>}
    </form>
  );
}
