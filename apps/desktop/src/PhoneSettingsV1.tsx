import { type RefObject, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { backend } from './api';
import { copyText } from './clipboard';
import { usePhoneStatus } from './usePhoneStatus';
import type {
  PairedPhoneV1 as PairedPhone,
  PhoneAddress,
  PhoneOfferState,
  PhonePairing,
  PhonesConfig,
  PhoneStatusV1 as PhoneStatus,
} from './types';

/**
 * Settings → Connections → Phones on a daemon from before Iroh: phones that
 * connect straight to it over `wss://`, at an address and port the user
 * chooses (`phones.toml`), pairing with a version 1 code. Kept for an older
 * linked host until the cleanup that removes `wss://`.
 */
export function PhoneSettingsV1({
  phones,
  setPhone,
  fail,
}: {
  /** `phones.toml`, with unsaved edits. */
  phones: PhonesConfig;
  setPhone<K extends keyof PhonesConfig>(key: K, value: PhonesConfig[K]): void;
  fail(error: unknown): void;
}) {
  return <PhoneControls phones={phones} set={setPhone} fail={fail} />;
}

const OTHER = '\u0000other';

const KINDS: Record<PhoneAddress['kind'], string> = {
  magicDns: 'Tailscale name',
  tailscale: 'Tailscale',
  vpn: 'VPN',
  lan: 'Local network',
  public: 'Public',
};

/**
 * Whether the daemon applies `phones` as the user set it, and listens at
 * exactly that address and port. The listener is always compared with what
 * the user set; a daemon that reports its setting is checked against it too.
 */
function applied(phones: PhonesConfig, status: PhoneStatus | undefined) {
  const setting = status?.setting;
  const address = phones.address.trim();
  const saved =
    !setting ||
    (setting.enabled === phones.enabled &&
      setting.address.trim() === address &&
      setting.port === phones.port);
  const listener = status?.listener;
  const listening =
    listener?.state === 'listening' &&
    listener.address === address &&
    listener.port === phones.port;
  return { saved, listening };
}

function PhoneControls({
  phones,
  set,
  fail,
}: {
  phones: PhonesConfig;
  set<K extends keyof PhonesConfig>(key: K, value: PhonesConfig[K]): void;
  fail(error: unknown): void;
}) {
  const status = usePhoneStatus<PhoneStatus>(fail);
  const [addresses, setAddresses] = useState<PhoneAddress[]>();
  const [other, setOther] = useState(false);
  const allow = useRef<HTMLInputElement>(null);
  useEffect(() => {
    let active = true;
    void backend<{ addresses: PhoneAddress[] }>('phone_addresses', {})
      .then((found) => {
        if (active) setAddresses(found.addresses);
      })
      .catch((error: unknown) => {
        if (!active) return;
        setAddresses([]);
        fail(error);
      });
    return () => {
      active = false;
    };
    // `fail` is the caller's reporter; asking for addresses once is enough.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const listed = addresses?.some((candidate) => candidate.address === phones.address);
  const custom = other || (Boolean(phones.address) && addresses !== undefined && !listed);
  const listener = status?.listener;
  const { saved, listening } = applied(phones, status);
  const ready = phones.enabled && saved && listening;
  return (
    <>
      <label className="check" data-search="phones.enabled">
        <input
          ref={allow}
          type="checkbox"
          checked={phones.enabled}
          onChange={(e) => set('enabled', e.target.checked)}
        />
        <span>Allow phones to connect</span>
      </label>
      <p className="muted">
        Your phone reaches this computer over a network you set up: Tailscale, WireGuard, or the
        same Wi-Fi. Each phone pairs once by scanning a code, and traffic is encrypted.
      </p>
      <label>
        <span>Address phones use</span>
        <select
          aria-label="Address phones use"
          data-search="phones.address"
          value={custom ? OTHER : phones.address}
          onChange={(e) => {
            if (e.target.value === OTHER) {
              setOther(true);
              return;
            }
            setOther(false);
            set('address', e.target.value);
          }}
        >
          {!phones.address && !custom && <option value="">Choose an address</option>}
          {addresses === undefined && phones.address && (
            <option value={phones.address}>{phones.address}</option>
          )}
          {addresses === undefined && (
            <option value="" disabled>
              Looking for addresses…
            </option>
          )}
          {addresses?.map((candidate) => (
            <option key={candidate.address} value={candidate.address}>
              {candidate.address} — {KINDS[candidate.kind]}
              {candidate.interface ? ` (${candidate.interface})` : ''}
            </option>
          ))}
          <option value={OTHER}>Another address or name…</option>
        </select>
      </label>
      {custom && (
        <label>
          <span>Address or name</span>
          <input
            aria-label="Address or name"
            key={phones.address}
            defaultValue={phones.address}
            placeholder="my-computer.local or 192.168.1.20"
            onBlur={(e) => {
              const address = e.target.value.trim();
              if (address !== phones.address) set('address', address);
            }}
          />
        </label>
      )}
      <label>
        <span>Port</span>
        <input
          aria-label="Port"
          data-search="phones.port"
          type="number"
          min={1}
          max={65535}
          key={phones.port}
          defaultValue={phones.port}
          onBlur={(e) => {
            const port = Number(e.target.value);
            if (Number.isInteger(port) && port >= 1 && port <= 65535 && port !== phones.port)
              set('port', port);
          }}
        />
      </label>
      <p className="muted" role="status">
        {describe(phones, status, saved)}
      </p>
      {ready && listener?.state === 'listening' && !listener.private && (
        <p className="phone-warning">
          The internet may reach this address. Pairing and encryption keep others out, but a
          Tailscale or local network address is safer.
        </p>
      )}
      <PairPhone ready={ready} fallback={allow} fail={fail} />
      <PairedPhones phones={status?.phones} fail={fail} />
      <ResetPhones fail={fail} />
    </>
  );
}

/**
 * What the status line says: what the daemon does now, and while it has not
 * yet applied what the user set, that it is getting there. Turning phones off
 * never reads as done before the listener stops.
 */
function describe(phones: PhonesConfig, status: PhoneStatus | undefined, saved: boolean) {
  const listener = status?.listener;
  if (!status) return 'Checking…';
  if (!phones.enabled) {
    return listener?.state === 'off'
      ? 'Phones can’t connect to this computer.'
      : 'Stopping… phones can still connect until this computer stops listening.';
  }
  if (!phones.address.trim()) return 'Choose the address your phone uses to reach this computer.';
  if (!saved) return 'Applying…';
  switch (listener?.state) {
    case 'listening':
      return `Phones can connect at ${listener.address}, port ${listener.port}.`;
    case 'waiting':
      return `Can’t accept phones yet: ${listener.error}. Retrying.`;
    default:
      return 'Starting…';
  }
}

/** A pairing code shown now: its secret part goes the moment it is spent or ends. */
interface Session {
  /** Which press of Pair a phone this is; a reply for another is stale. */
  id: number;
  offer?: string;
  /** The link and QR code: the password itself. Dropped when it ends. */
  secret?: Pick<PhonePairing, 'link' | 'svg'>;
  expiresAt?: number;
  outcome?: 'pairing' | { paired: string } | 'expired' | 'closed';
  copy?: 'copying' | 'copied';
}

/** How often the panel asks whether a phone used the code. */
const POLL_MS = 1000;

/** Opens a one-time code and shows it until a phone uses it, it expires, or the user closes it. */
function PairPhone({
  ready,
  fallback,
  fail,
}: {
  ready: boolean;
  /** Where focus goes when the panel closes while Pair a phone is disabled. */
  fallback: RefObject<HTMLElement | null>;
  fail(error: unknown): void;
}) {
  const [session, setSession] = useState<Session>();
  const [now, setNow] = useState(() => Date.now());
  // The session that may still change what shows, and its open offer, which
  // a close or an unmount cancels. Replies for any other session are stale.
  const current = useRef<{ id: number; offer?: string }>(undefined);
  const sessions = useRef(0);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const restore = useRef(false);
  const report = useRef(fail);
  useEffect(() => {
    report.current = fail;
  }, [fail]);

  const cancel = (offer: string) => {
    void backend('phone_pair_cancel', { offer }).catch((error: unknown) => report.current(error));
  };
  // A code left open when Settings goes away stops working.
  useEffect(
    () => () => {
      const open = current.current;
      current.current = undefined;
      if (open?.offer) cancel(open.offer);
    },
    [],
  );

  /** Ends the session's secret: spent, expired, or cancelled. */
  const end = (id: number, outcome: NonNullable<Session['outcome']>) => {
    if (current.current?.id !== id) return;
    current.current = { id };
    setSession((shown) =>
      shown?.id === id
        ? { id, outcome, ...(outcome === 'pairing' ? { offer: shown.offer } : {}) }
        : shown,
    );
  };

  const offer = session?.offer;
  const sessionId = session?.id;
  const live = session?.outcome === undefined || session.outcome === 'pairing';
  // One status request in flight per offer; the next follows its answer.
  useEffect(() => {
    if (sessionId === undefined || !offer || !live) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let reported = false;
    const ask = () => {
      void backend<PhoneOfferState>('phone_pair_state', { offer })
        .then((next) => {
          if (!active || current.current?.id !== sessionId) return;
          if (next.state === 'paired') {
            end(sessionId, { paired: next.name });
            return;
          }
          if (next.state === 'closed') {
            end(sessionId, 'closed');
            return;
          }
          if (next.state === 'pairing') {
            // Spent: a phone is pairing with it. Its secret goes now.
            setSession((shown) =>
              shown?.id === sessionId && shown.outcome !== 'pairing'
                ? { id: sessionId, offer, outcome: 'pairing' }
                : shown,
            );
            current.current = { id: sessionId };
          }
          timer = setTimeout(ask, POLL_MS);
        })
        .catch((error: unknown) => {
          if (!active) return;
          if (!reported) report.current(error);
          reported = true;
          timer = setTimeout(ask, POLL_MS * 2);
        });
    };
    timer = setTimeout(ask, POLL_MS);
    return () => {
      active = false;
      if (timer) clearTimeout(timer);
    };
  }, [sessionId, offer, live]);

  // At its deadline the code is gone here too, to the millisecond; the
  // countdown only redraws.
  const expiresAt = session?.secret ? session.expiresAt : undefined;
  useEffect(() => {
    if (sessionId === undefined || expiresAt === undefined) return;
    const deadline = setTimeout(
      () => {
        const open = current.current;
        if (open?.id === sessionId && open.offer) cancel(open.offer);
        end(sessionId, 'expired');
      },
      Math.max(0, expiresAt - Date.now()),
    );
    const tick = setInterval(() => setNow(Date.now()), 1000);
    return () => {
      clearTimeout(deadline);
      clearInterval(tick);
    };
  }, [sessionId, expiresAt]);

  // Focus follows the panel: into it when it opens or changes, while focus
  // was in it or on nothing; back to Pair a phone when it closes.
  const phase = session
    ? session.outcome === undefined
      ? session.secret
        ? 'code'
        : 'opening'
      : typeof session.outcome === 'object'
        ? 'paired'
        : session.outcome
    : 'none';
  useLayoutEffect(() => {
    if (phase === 'none') {
      if (restore.current) {
        const target =
          trigger.current && !trigger.current.disabled ? trigger.current : fallback.current;
        target?.focus();
      }
      restore.current = false;
      return;
    }
    const focused = document.activeElement;
    if (
      !focused ||
      focused === document.body ||
      focused === trigger.current ||
      panel.current?.contains(focused)
    )
      heading.current?.focus();
  }, [phase, fallback]);

  const start = () => {
    const previous = current.current;
    if (previous?.offer) cancel(previous.offer);
    const id = ++sessions.current;
    current.current = { id };
    setSession({ id });
    void backend<PhonePairing>('phone_pair', {})
      .then((opened) => {
        if (current.current?.id !== id) {
          // Closed, replaced or unmounted while it was made: it never shows.
          cancel(opened.offer);
          return;
        }
        if (opened.expiresAt <= Date.now()) {
          // Expired on its way here: its secret never shows.
          cancel(opened.offer);
          current.current = { id };
          setSession({ id, outcome: 'expired' });
          return;
        }
        current.current = { id, offer: opened.offer };
        setNow(Date.now());
        setSession({
          id,
          offer: opened.offer,
          secret: { link: opened.link, svg: opened.svg },
          expiresAt: opened.expiresAt,
        });
      })
      .catch((error: unknown) => {
        if (current.current?.id !== id) return;
        current.current = undefined;
        restore.current = true;
        setSession(undefined);
        report.current(error);
      });
  };
  const close = () => {
    const open = current.current;
    current.current = undefined;
    if (open?.offer) cancel(open.offer);
    restore.current = true;
    setSession(undefined);
  };
  const copy = () => {
    const shown = session;
    if (!shown?.secret) return;
    const { id } = shown;
    setSession({ ...shown, copy: 'copying' });
    void copyText(shown.secret.link)
      .then(() =>
        setSession((now) => (now?.id === id && now.secret ? { ...now, copy: 'copied' } : now)),
      )
      .catch((error: unknown) => {
        setSession((now) => (now?.id === id ? { ...now, copy: undefined } : now));
        report.current(error);
      });
  };

  return (
    <>
      <p>
        <button
          ref={trigger}
          type="button"
          disabled={!ready || session !== undefined}
          title={ready ? undefined : 'Allow phones to connect and choose an address first'}
          onClick={start}
        >
          Pair a phone
        </button>
      </p>
      {session && (
        <div
          ref={panel}
          className="phone-pairing"
          role="group"
          aria-labelledby="phone-pairing-heading"
        >
          <h4 id="phone-pairing-heading" ref={heading} tabIndex={-1}>
            Pair a phone
          </h4>
          <PairingBody session={session} now={now} onCopy={copy} onNew={start} onClose={close} />
        </div>
      )}
    </>
  );
}

function PairingBody({
  session,
  now,
  onCopy,
  onNew,
  onClose,
}: {
  session: Session;
  now: number;
  onCopy(): void;
  onNew(): void;
  onClose(): void;
}) {
  const { outcome, secret } = session;
  if (typeof outcome === 'object')
    return (
      <>
        <p role="status">Paired {outcome.paired}.</p>
        <button type="button" onClick={onClose}>
          Done
        </button>
      </>
    );
  if (outcome === 'pairing')
    return (
      <>
        <p role="status">A phone is pairing…</p>
        <button type="button" onClick={onClose}>
          Close
        </button>
      </>
    );
  if (outcome === 'expired' || outcome === 'closed')
    return (
      <>
        <p role="status">
          {outcome === 'expired'
            ? 'This code expired before a phone used it.'
            : 'This code no longer works.'}
        </p>
        <button type="button" onClick={onNew}>
          New code
        </button>
        <button type="button" onClick={onClose}>
          Close
        </button>
      </>
    );
  if (!secret)
    return (
      <>
        <p role="status">Making a code…</p>
        <button type="button" onClick={onClose}>
          Cancel
        </button>
      </>
    );
  const left = Math.max(0, Math.ceil(((session.expiresAt ?? now) - now) / 1000));
  return (
    <>
      <img
        alt="Pairing code: scan it with the River Pilot app"
        src={`data:image/svg+xml;utf8,${encodeURIComponent(secret.svg)}`}
        width={240}
        height={240}
      />
      <p>
        Scan this with your phone’s camera or the River Pilot app, or open the link on the phone. It works
        once, for {Math.floor(left / 60)}:{String(left % 60).padStart(2, '0')}. Treat it like a
        password.
      </p>
      <label>
        <span>Pairing link</span>
        <input aria-label="Pairing link" readOnly value={secret.link} />
      </label>
      <button type="button" disabled={session.copy === 'copying'} onClick={onCopy}>
        {session.copy === 'copying'
          ? 'Copying…'
          : session.copy === 'copied'
            ? 'Copied'
            : 'Copy link'}
      </button>
      <button type="button" onClick={onClose}>
        Cancel
      </button>
    </>
  );
}

const PLATFORMS: Record<PairedPhone['platform'], string> = {
  ios: 'iPhone',
  android: 'Android',
  other: 'Phone',
};

function date(at: string | undefined) {
  if (!at) return '';
  const parsed = new Date(at);
  return Number.isNaN(parsed.getTime())
    ? at
    : parsed.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
}

/** The phones paired with this host, each with Revoke. */
function PairedPhones({
  phones,
  fail,
}: {
  /** `undefined` until the daemon has answered. */
  phones: PairedPhone[] | undefined;
  fail(error: unknown): void;
}) {
  const [revoking, setRevoking] = useState<ReadonlySet<string>>(new Set());
  if (!phones) return <p className="muted">Loading paired phones…</p>;
  if (!phones.length) return <p className="muted">No phones are paired.</p>;
  const settle = (id: string) =>
    setRevoking((now) => {
      const next = new Set(now);
      next.delete(id);
      return next;
    });
  return (
    <ul className="daemon-list" aria-label="Paired phones">
      {phones.map((phone) => (
        <li key={phone.id} data-phone={phone.id}>
          <span>
            <strong title={phone.name}>{phone.name}</strong>
            <small>
              {PLATFORMS[phone.platform] ?? 'Phone'} · paired {date(phone.pairedAt)} ·{' '}
              {phone.connected
                ? 'connected'
                : phone.lastSeenAt
                  ? `last seen ${date(phone.lastSeenAt)}`
                  : 'not seen since pairing'}
            </small>
          </span>
          <button
            type="button"
            disabled={revoking.has(phone.id)}
            title={`Remove ${phone.name}: it disconnects now and must pair again`}
            onClick={() => {
              setRevoking((now) => new Set(now).add(phone.id));
              void backend('phone_revoke', { id: phone.id })
                .catch(fail)
                .finally(() => settle(phone.id));
            }}
          >
            {revoking.has(phone.id) ? 'Revoking…' : 'Revoke'}
          </button>
        </li>
      ))}
    </ul>
  );
}

/** Unpairs every phone and makes a new key, after a second click. */
function ResetPhones({ fail }: { fail(error: unknown): void }) {
  const [asking, setAsking] = useState(false);
  const [resetting, setResetting] = useState(false);
  if (!asking)
    return (
      <p>
        <button type="button" className="link" onClick={() => setAsking(true)}>
          Unpair every phone…
        </button>
      </p>
    );
  return (
    <p className="phone-warning">
      Every phone disconnects and must pair again; this computer gets a new encryption key.{' '}
      <button
        type="button"
        disabled={resetting}
        onClick={() => {
          setResetting(true);
          void backend('phone_reset', {})
            .then(() => setAsking(false))
            .catch(fail)
            .finally(() => setResetting(false));
        }}
      >
        {resetting ? 'Unpairing…' : 'Unpair every phone'}
      </button>{' '}
      <button type="button" disabled={resetting} onClick={() => setAsking(false)}>
        Keep them
      </button>
    </p>
  );
}
