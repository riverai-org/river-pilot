import { listen } from '@tauri-apps/api/event';
import { useCallback, useEffect, useRef, useState } from 'react';
import { backend } from './api';
import { errorText, report } from './report';
import { refreshSharing, useSharingState } from './sharingOffers';

/** What happened between this daemon and a linked host for one sign-in
 * (crates/core/src/linked_sign_in.rs, `Kind`). */
export type LinkedSignInKind =
  | 'signed_in'
  | 'signed_in_elsewhere'
  | 'signed_out'
  | 'ended'
  | 'skipped'
  | 'failed'
  | 'not_yet'
  | 'older';

export interface LinkedSignInOutcome {
  kind: LinkedSignInKind;
  detail?: string;
  /** The model the host kept for new threads when this daemon signed it in;
   * absent from a host or a daemon from before it said so. */
  kept?: { model: string; command: string; shares: boolean };
  at: string;
}

/** One sign-in between this daemon and one linked host, both ways. */
export interface LinkedSignIn {
  /** What Settings calls the sign-in. */
  label: string;
  /** What this daemon did for the host. */
  given?: LinkedSignInOutcome;
  /** What the host did for this daemon. */
  received?: LinkedSignInOutcome;
  /** A session made for the host that the server could not be told to
   * end yet: shown until it is. */
  cleanup?: LinkedSignInOutcome;
}

/** By host id, then account. */
export type LinkedSignIns = Record<string, Record<string, LinkedSignIn>>;

const EVENT = 'river-pilot-linked-sign-ins';

/** Whether `error` says the daemon runs a River Pilot from before linked sign-ins. */
const older = (error: unknown) => /Unknown backend operation/.test(errorText(error));

/** The daemon's linked sign-ins; empty from a daemon from before them. */
export function readLinkedSignIns(): Promise<LinkedSignIns> {
  return backend<{ hosts?: LinkedSignIns }>('linked_sign_ins', {}).then(
    (loaded) => (loaded?.hosts && !Array.isArray(loaded.hosts) ? loaded.hosts : {}),
    (error: unknown) => {
      if (older(error)) return {};
      throw error;
    },
  );
}

/**
 * The daemon's linked sign-ins, kept current, and a reload. Only the newest
 * read lands, so an earlier answer never undoes a later one; a read that
 * fails keeps what was shown and is reported.
 */
export function useLinkedSignIns(
  read: () => Promise<LinkedSignIns> = readLinkedSignIns,
): [LinkedSignIns, () => Promise<void>] {
  const [signIns, setSignIns] = useState<LinkedSignIns>({});
  const latest = useRef(0);
  const load = useCallback(() => {
    const asked = ++latest.current;
    return read().then(
      (loaded) => {
        if (asked === latest.current) setSignIns(loaded);
      },
      (error: unknown) => {
        if (asked === latest.current) void report(error);
      },
    );
  }, [read]);
  useEffect(() => {
    let live = true;
    // Read once listening, so no change made before then is missed. The
    // event says something changed; what is current is read from the
    // daemon.
    const unlisten = listen(EVENT, () => {
      if (live) void load();
    });
    unlisten.then(
      () => {
        if (live) void load();
      },
      (error: unknown) => {
        if (live) void report(error);
      },
    );
    return () => {
      live = false;
      latest.current += 1;
      void unlisten.then(
        (stop) => stop(),
        () => {},
      );
    };
  }, [load]);
  return [signIns, load];
}

/** What this computer did for the host `host` with the sign-in `label`, in words. */
function given(outcome: LinkedSignInOutcome, host: string, label: string): string {
  const detail = outcome.detail ? `: ${outcome.detail}` : '';
  switch (outcome.kind) {
    case 'signed_in':
      return `Signed ${host} in to ${label}`;
    case 'signed_in_elsewhere':
      return outcome.detail
        ? `${outcome.detail} signed ${host} in to ${label}`
        : `${host} is signed in to ${label} on its own`;
    case 'signed_out':
      return `${host} is signed out of ${label}${detail}`;
    case 'ended':
      return `${host}’s ${label} session was ended at the server`;
    case 'skipped':
      return `${host} was not signed in to ${label}${detail}`;
    case 'failed':
      return `Couldn’t sign ${host} in to ${label}${detail}`;
    case 'not_yet':
      return `Can’t sign ${host} in to ${label} yet${detail}`;
    case 'older':
      return `${host} runs an older River Pilot; update it to sign it in to ${label} from here`;
  }
}

/** What the host `host` did for this computer with the sign-in `label`, in words. */
function received(outcome: LinkedSignInOutcome, host: string, label: string): string {
  const detail = outcome.detail ? `: ${outcome.detail}` : '';
  switch (outcome.kind) {
    case 'signed_in':
      return `${host} signed this computer in to ${label}`;
    case 'signed_out':
      return `${host} signed this computer out of ${label}`;
    case 'failed':
      return `${host} couldn’t sign this computer in to ${label}${detail}`;
    default:
      return `${host}: ${label}${detail}`;
  }
}

/**
 * What the host `host` kept for new threads, and how to use the account's
 * model there instead, with what sharing that means: the account is the one
 * signed in here, so what it shares is known here. A model that needs sharing
 * while it is off is not led to.
 */
function KeptModel({
  kept,
  host,
  account,
  label,
}: {
  kept: NonNullable<LinkedSignInOutcome['kept']>;
  host: string;
  account: string;
  label: string;
}) {
  useEffect(() => void refreshSharing(), []);
  const offer = useSharingState(account);
  const shared = offer ? offer.enabled && 'is' : kept.shares && 'may be';
  return (
    <div role="status" data-kind="kept">
      <span className="muted">
        {`${host} keeps using ${kept.model} for new threads.`}
        {(!offer || offer.enabled || !offer.required) && (
          <>
            {` To use ${label}’s model instead, run `}
            <code>{kept.command}</code>
            {` on ${host}.`}
            {shared && ` What new threads send to that model ${shared} shared with ${label}.`}
          </>
        )}
      </span>
    </div>
  );
}

/** Whether the host holds a session this daemon can sign it out of. */
const signedIn = (outcome?: LinkedSignInOutcome) =>
  outcome?.kind === 'signed_in' || outcome?.kind === 'signed_in_elsewhere';

/** Whether this daemon may sign the host in on the person's word. */
const offerable = (outcome?: LinkedSignInOutcome) =>
  outcome?.kind === 'signed_out' ||
  outcome?.kind === 'ended' ||
  outcome?.kind === 'failed' ||
  outcome?.kind === 'not_yet' ||
  outcome?.kind === 'skipped';

/**
 * One linked host's sign-ins, each a line under its row in Settings: what
 * this computer did for the host, with Sign out or Sign in, and what the
 * host did for this computer. Failures name the host and say why; the next
 * link-up or sign-in change tries again.
 */
export function LinkedSignInLines({
  name,
  signIns,
  columns,
  busy,
  run,
}: {
  name: string;
  signIns: Record<string, LinkedSignIn> | undefined;
  columns: number;
  busy: boolean;
  run(method: 'linked_sign_in_offer' | 'linked_sign_in_release', account: string): void;
}) {
  if (!signIns) return null;
  return (
    <>
      {Object.entries(signIns).map(([account, signIn]) => (
        <tr key={account} className="linked-sign-in" data-account={account} role="row">
          <td colSpan={columns} role="cell">
            {signIn.given && (
              <div role="status" data-kind={signIn.given.kind}>
                <span
                  className={signIn.given.kind === 'failed' ? 'linked-sign-in-failed' : 'muted'}
                >
                  {given(signIn.given, name, signIn.label)}
                </span>
                {signedIn(signIn.given) && (
                  <button
                    type="button"
                    className="subtle"
                    disabled={busy}
                    aria-label={`Sign ${name} out of ${signIn.label}`}
                    onClick={() => run('linked_sign_in_release', account)}
                  >
                    Sign out
                  </button>
                )}
                {offerable(signIn.given) && (
                  <button
                    type="button"
                    className="subtle"
                    disabled={busy}
                    aria-label={`Sign ${name} in to ${signIn.label}`}
                    onClick={() => run('linked_sign_in_offer', account)}
                  >
                    {signIn.given.kind === 'signed_out'
                      ? 'Sign in'
                      : signIn.given.kind === 'ended'
                        ? 'Sign in again'
                        : 'Try again'}
                  </button>
                )}
              </div>
            )}
            {signIn.given?.kept && (
              <KeptModel
                kept={signIn.given.kept}
                host={name}
                account={account}
                label={signIn.label}
              />
            )}
            {signIn.cleanup && (
              <div role="status" data-kind="cleanup">
                <span className="linked-sign-in-failed">{signIn.cleanup.detail}</span>
              </div>
            )}
            {signIn.received && (
              <div role="status" data-kind={signIn.received.kind}>
                <span
                  className={signIn.received.kind === 'failed' ? 'linked-sign-in-failed' : 'muted'}
                >
                  {received(signIn.received, name, signIn.label)}
                </span>
              </div>
            )}
          </td>
        </tr>
      ))}
    </>
  );
}
