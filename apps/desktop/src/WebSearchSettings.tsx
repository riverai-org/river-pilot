import { useEffect, useRef, useState } from 'react';
import { backend } from './api';
import { SettingsGroup } from './settingsSearch';

/** What the host reports about its web search key; never the key itself. */
export interface WebSearchStatus {
  configured: boolean;
  today: number;
  dailyLimit: number;
  threadDailyLimit: number;
  /** The signed-in accounts whose service searches for threads on its models
   * while no key is saved; absent from an older host. */
  accounts?: AccountSearch[];
}

export interface AccountSearch {
  name: string;
  /** Who else the service gives a query to, in a sentence of its own. */
  disclosure: string;
  usedToday: number;
  /** `null` for no limit. */
  dailyLimit: number | null;
}

const count = new Intl.NumberFormat();

/**
 * The Serper API key for agents' `web_search` tool on this computer: set,
 * replace, or remove it. The saved key is never read back, so the field only
 * ever holds what the user is typing.
 */
export function WebSearchSettings() {
  const [status, setStatus] = useState<WebSearchStatus | null>(null);
  const [draft, setDraft] = useState('');
  const [replacing, setReplacing] = useState(false);
  const [busy, setBusy] = useState<'save' | 'remove' | null>(null);
  const [error, setError] = useState('');
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    void backend<WebSearchStatus>('web_search', {})
      .then((next) => mounted.current && setStatus(next))
      .catch(() => mounted.current && setError('Couldn’t read the web search settings.'));
    return () => {
      mounted.current = false;
    };
  }, []);

  const run = async (kind: 'save' | 'remove') => {
    if (busy) return;
    setBusy(kind);
    setError('');
    try {
      const next =
        kind === 'save'
          ? await backend<WebSearchStatus>('web_search_set_key', { key: draft })
          : await backend<WebSearchStatus>('web_search_remove_key', {});
      if (!mounted.current) return;
      setStatus(next);
      setDraft('');
      setReplacing(false);
    } catch (failure) {
      if (!mounted.current) return;
      setError(
        kind === 'save'
          ? `Couldn’t save the key: ${String(failure).replace(/^Error: /, '')}`
          : 'Couldn’t remove the key. Try again.',
      );
    } finally {
      if (mounted.current) setBusy(null);
    }
  };

  const editing = status !== null && (!status.configured || replacing);
  return (
    <SettingsGroup
      title="Serper"
      aria-label="Web search"
      data-search-also="Web search"
      aria-busy={busy !== null}
    >
      <p className="muted">
        A serper.dev key gives agents on this computer a <code>web_search</code> tool. It stays in a
        private file here and is never shown again; a linked host needs its own key. While a key is
        saved, agents search only with it, never with an account.
      </p>
      <p role="status">
        {busy === 'save'
          ? 'Saving key…'
          : busy === 'remove'
            ? 'Removing key…'
            : status === null
              ? error
                ? ''
                : 'Checking…'
              : status.configured
                ? 'API key saved'
                : 'No API key saved'}
      </p>
      {status &&
        !status.configured &&
        status.accounts?.map((account) => (
          <p key={account.name}>
            Threads on {account.name}’s models search with your {account.name} account. Each search
            goes to {account.name}. {account.disclosure}{' '}
            {account.dailyLimit === null
              ? `Searches today: ${count.format(account.usedToday)}.`
              : `Searches today: ${count.format(account.usedToday)} of ${count.format(account.dailyLimit)}.`}{' '}
            This count resets at midnight UTC.
          </p>
        ))}
      {status?.configured && !replacing && (
        <div className="row">
          <span aria-label="Saved API key" className="web-search-mask">
            ••••••••••••••••
          </span>
          <button
            type="button"
            disabled={busy !== null}
            onClick={() => {
              setReplacing(true);
            }}
          >
            Replace key
          </button>
          <button
            type="button"
            disabled={busy !== null}
            onClick={() => {
              void run('remove');
            }}
          >
            Remove key
          </button>
        </div>
      )}
      {editing && (
        <form
          className="row web-search-key"
          onSubmit={(event) => {
            event.preventDefault();
            if (draft.trim()) void run('save');
          }}
        >
          <label>
            <span>API key</span>
            <input
              type="password"
              autoComplete="off"
              spellCheck={false}
              disabled={busy !== null}
              value={draft}
              onChange={(event) => setDraft(event.target.value)}
            />
          </label>
          <button type="submit" disabled={busy !== null || !draft.trim()}>
            Save key
          </button>
          {replacing && (
            <button
              type="button"
              disabled={busy !== null}
              onClick={() => {
                setReplacing(false);
                setDraft('');
              }}
            >
              Cancel
            </button>
          )}
        </form>
      )}
      {error && <p role="alert">{error}</p>}
      {status && (
        <p className="muted">
          Queries with your own key today on this computer: {count.format(status.today)} of{' '}
          {count.format(status.dailyLimit)}. Each thread may send{' '}
          {count.format(status.threadDailyLimit)} a day; counts reset at local midnight.
        </p>
      )}
    </SettingsGroup>
  );
}
