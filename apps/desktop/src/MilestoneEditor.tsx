import { useState } from 'react';
import { onBackdropClick, useEscape } from './hooks';
import type { Milestone } from './types';

export function MilestoneEditor({
  value,
  close,
  save,
}: {
  value: Partial<Milestone>;
  close(): void;
  save(value: Partial<Milestone>): Promise<void>;
}) {
  const [draft, setDraft] = useState(value);
  const [evidenceText, setEvidenceText] = useState(value.evidence?.join('\n') ?? '');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  useEscape(true, close);
  return (
    <div className="modal-backdrop" data-tauri-drag-region="deep" onClick={onBackdropClick(close)}>
      <form
        className="modal"
        data-tauri-drag-region="false"
        onSubmit={(e) => {
          e.preventDefault();
          setBusy(true);
          void save({
            ...draft,
            evidence: evidenceText
              .split('\n')
              .map((s) => s.trim())
              .filter(Boolean),
          }).catch((e) => {
            setError(String(e));
            setBusy(false);
          });
        }}
      >
        <div className="row">
          <h2>Record a result</h2>
          <button type="button" onClick={close}>
            ×
          </button>
        </div>
        <label>
          Result
          <input
            required
            aria-label="Milestone title"
            value={draft.title}
            onChange={(e) => setDraft({ ...draft, title: e.target.value })}
          />
        </label>
        <div className="row">
          <label>
            Kind
            <select
              aria-label="Milestone kind"
              value={draft.kind}
              onChange={(e) => setDraft({ ...draft, kind: e.target.value as Milestone['kind'] })}
            >
              {['feature', 'bug', 'investigation', 'triage', 'benchmark', 'cleanup'].map((k) => (
                <option key={k}>{k}</option>
              ))}
            </select>
          </label>
          <label>
            State
            <select
              aria-label="Milestone state"
              value={draft.state}
              onChange={(e) => setDraft({ ...draft, state: e.target.value as Milestone['state'] })}
            >
              {['planned', 'completed', 'abandoned'].map((k) => (
                <option key={k}>{k}</option>
              ))}
            </select>
          </label>
        </div>
        <label>
          Project area
          <input
            aria-label="Milestone area"
            value={draft.area}
            onChange={(e) => setDraft({ ...draft, area: e.target.value })}
          />
        </label>
        <label>
          Evidence references, one per line
          <textarea
            aria-label="Milestone evidence"
            value={evidenceText}
            onChange={(e) => setEvidenceText(e.target.value)}
          />
        </label>
        {error && <p role="alert">{error}</p>}
        <button className="primary" disabled={busy}>
          Save result
        </button>
      </form>
    </div>
  );
}
