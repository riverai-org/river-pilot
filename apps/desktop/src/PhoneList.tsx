import { type ReactNode, useEffect, useRef, useState } from 'react';
import { backend } from './api';
import { useEscape } from './hooks';
import { NETWORKS, REPORTED, connectionKind, day, deviceType, lastActive } from './phoneText';
import type { PairedPhone } from './types';

/**
 * The phones paired with this host, most recently active first (the
 * daemon's order), each with what it is, how and from where it last
 * connected, and Rename and Revoke; then Unpair every phone. The list stays
 * on this computer.
 */
export function PhoneList({
  phones,
}: {
  /** `undefined` until the daemon has answered. */
  phones: PairedPhone[] | undefined;
}) {
  const [revoking, setRevoking] = useState<PairedPhone>();
  const [unpairing, setUnpairing] = useState(false);
  if (!phones) return <p className="muted">Loading paired phones…</p>;
  const openRevoke = (phone: PairedPhone) => {
    setRevoking(phone);
  };
  const openUnpairAll = () => {
    setUnpairing(true);
  };
  return (
    <>
      {phones.length ? (
        <ul className="phone-list" aria-label="Paired phones">
          {phones.map((phone) => (
            <PhoneRow key={phone.id} phone={phone} onRevoke={() => openRevoke(phone)} />
          ))}
        </ul>
      ) : (
        <p className="muted">No phones are paired.</p>
      )}
      {phones.length > 0 && (
        <p>
          <button type="button" className="link" onClick={openUnpairAll}>
            Unpair every phone…
          </button>
        </p>
      )}
      {revoking && (
        <PhoneConfirm
          title={
            <>
              Revoke <bdi>{revoking.name}</bdi>?
            </>
          }
          action="Revoke"
          busy="Revoking…"
          run={() => {
            return backend('phone_revoke', { id: revoking.id });
          }}
          close={() => setRevoking(undefined)}
        >
          <p>
            Only this phone is removed. It disconnects now, and pairs again only with a new code you
            allow here.
          </p>
          <p>No key changes, and your other phones stay connected.</p>
        </PhoneConfirm>
      )}
      {unpairing && (
        <PhoneConfirm
          title="Unpair every phone?"
          action="Unpair every phone"
          busy="Unpairing…"
          run={() => {
            return backend('phone_unpair_all', {});
          }}
          close={() => setUnpairing(false)}
        >
          <p>
            Every paired phone disconnects now, and each pairs again only with a new code you allow
            here.
          </p>
          <p>This computer’s connection key stays the same.</p>
        </PhoneConfirm>
      )}
    </>
  );
}

/** A phone's own report of its public address: always marked as its word, never as checked. */
export function ReportedAddress({ ip }: { ip: string }) {
  return (
    <span className="phone-reported">
      {ip} <span className="muted">({REPORTED})</span>
    </span>
  );
}

/**
 * Where a phone's latest connection came from: the address this computer
 * saw, and its network; or, through a relay, the relay, beside the address
 * the phone reports.
 */
function Address({ phone }: { phone: PairedPhone }) {
  if (phone.path === 'relayed')
    return (
      <>
        {phone.relay ? `Relayed via ${phone.relay}` : 'Relayed'}
        {phone.reportedIp && (
          <>
            {' · '}
            <ReportedAddress ip={phone.reportedIp} />
          </>
        )}
      </>
    );
  if (phone.ip)
    return (
      <>
        {phone.ip}
        {phone.ipKind && <span className="muted"> · {NETWORKS[phone.ipKind]}</span>}
      </>
    );
  return <>—</>;
}

function PhoneRow({ phone, onRevoke }: { phone: PairedPhone; onRevoke(): void }) {
  const [renaming, setRenaming] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (renaming) field.current?.select();
  }, [renaming]);
  const rename = () => {
    setError('');
    setRenaming(true);
  };
  const stop = () => {
    setError('');
    setRenaming(false);
  };
  const save = () => {
    const name = field.current?.value.trim() ?? '';
    if (!name || saving) return;
    if (name === phone.name) {
      setRenaming(false);
      return;
    }
    setSaving(true);
    setError('');
    void backend('phone_rename', { id: phone.id, name })
      .then(() => setRenaming(false))
      .catch((failure: unknown) =>
        setError(failure instanceof Error ? failure.message : String(failure)),
      )
      .finally(() => setSaving(false));
  };
  return (
    <li data-phone={phone.id}>
      {renaming ? (
        <form
          className="phone-rename"
          onSubmit={(event) => {
            event.preventDefault();
            save();
          }}
        >
          <input
            ref={field}
            aria-label={`New name for ${phone.name}`}
            defaultValue={phone.name}
            disabled={saving}
            onKeyDown={(event) => {
              if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                stop();
              }
            }}
          />
          <button type="submit" disabled={saving}>
            {saving ? 'Saving…' : 'Save'}
          </button>
          <button type="button" disabled={saving} onClick={stop}>
            Cancel
          </button>
          {error && (
            <p className="phone-warning" role="alert">
              Couldn’t rename it: {error}
            </p>
          )}
        </form>
      ) : (
        <div className="phone-row-head">
          <strong title={phone.name}>
            <bdi>{phone.name}</bdi>
          </strong>
          <span className="phone-row-actions">
            <button type="button" className="link" onClick={rename}>
              Rename
            </button>
            <button
              type="button"
              title={`Remove ${phone.name}: it disconnects now and must pair again`}
              onClick={onRevoke}
            >
              Revoke
            </button>
          </span>
        </div>
      )}
      <dl className="phone-facts">
        <dt>Type</dt>
        <dd>
          <bdi>{deviceType(phone)}</bdi>
        </dd>
        <dt>Connection</dt>
        <dd>{connectionKind(phone)}</dd>
        <dt>IP</dt>
        <dd>
          <Address phone={phone} />
        </dd>
        <dt>Last active</dt>
        <dd>{lastActive(phone)}</dd>
        <dt>Paired</dt>
        <dd>{day(phone.pairedAt)}</dd>
      </dl>
    </li>
  );
}

/**
 * A confirmation for a phones action that cannot be undone: it says what
 * happens, and runs only on its own button. One that fails says so here and
 * stays open, as an inline error does.
 */
export function PhoneConfirm({
  title,
  action,
  busy,
  run,
  close,
  children,
}: {
  title: ReactNode;
  /** The button that does it. */
  action: string;
  /** What the button says while it runs. */
  busy: string;
  run(): Promise<unknown>;
  close(): void;
  children: ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState('');
  const cancel = () => {
    close();
  };
  useEscape(!running, close);
  useEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);
  return (
    <dialog
      className="modal phone-confirm"
      ref={dialog}
      aria-labelledby="phone-confirm-title"
      onCancel={(event) => {
        event.preventDefault();
        if (!running) close();
      }}
    >
      <h2 id="phone-confirm-title">{title}</h2>
      {children}
      {error && <p role="alert">{error}</p>}
      <div className="delete-actions">
        <button type="button" autoFocus disabled={running} onClick={cancel}>
          Cancel
        </button>
        <button
          type="button"
          className="danger"
          disabled={running}
          onClick={() => {
            setRunning(true);
            setError('');
            run()
              .then(close)
              .catch((failure: unknown) => {
                setRunning(false);
                setError(failure instanceof Error ? failure.message : String(failure));
              });
          }}
        >
          {running ? busy : action}
        </button>
      </div>
    </dialog>
  );
}
