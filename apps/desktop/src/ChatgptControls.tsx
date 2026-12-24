import { invoke } from '@tauri-apps/api/core';
import { ErrorDetails } from './ErrorDetails';
import { listen } from '@tauri-apps/api/event';
import { useCallback, useEffect, useRef, useState } from 'react';
import { openWebUrl, safeWebUrl } from './openLink';
import { PageLink } from './PageLink';
import { reportUnscoped } from './report';
import type { SignInConfig } from './types';

export interface ChatgptStatus {
  signedIn: boolean;
  ready: boolean;
  requiresReauth: boolean;
  /** Where to appeal, when the account is blocked; `requiresReauth` is set too. */
  appealUrl?: string;
  /** With `appealUrl`, what went wrong since, such as a sign-in to another account that failed. */
  attemptError?: string;
  email: string | null;
  plan: string | null;
  pending: boolean;
  error: string | null;
  /** The account also signs in with a code copied from the server's page. */
  codeSignIn?: boolean;
  /** The sign-in in progress waits for that code. */
  awaitingCode?: boolean;
  /** Why the host cannot sign in to this account at all: a vendor sign-in its build leaves out. */
  unavailable?: string;
  /** The linked host whose River Pilot signed this one in, by its name; absent for a sign-in made here. */
  signedInBy?: string;
  /** Whether this daemon supports retrying a session refresh (`chatgpt_retry`). */
  canRetry?: boolean;
}

type Operation = 'begin' | 'cancel' | 'sign_out' | 'retry' | 'code_begin' | 'code_finish';

const chatgptStatus = () => invoke<ChatgptStatus>('chatgpt_status');
const chatgptRun = (operation: Operation) => invoke(`chatgpt_${operation}`);

/** Says that the account is blocked and where to appeal, never why. */
export function AccountBlocked({ label, appealUrl }: { label: string; appealUrl: string }) {
  return (
    <p role="alert">
      Your {label} account is blocked. If you think this is a mistake,{' '}
      <PageLink url={appealUrl} label="submit an appeal" />.
    </p>
  );
}

/**
 * The ChatGPT account, while `offered` (`useChatgptOffered`): this desktop
 * and its host both have ChatGPT's sign-in, which a build has only when
 * `RIVER_PILOT_PROVIDER_SIGNIN` names `openai`. Otherwise it asks nothing.
 */
export function useChatgpt(offered: boolean) {
  return useAccount(chatgptStatus, chatgptRun, 'river-pilot-chatgpt', offered);
}

/** Whether the host's presets offer ChatGPT's sign-in; unknown while they load. */
export function offersChatgpt(presets: readonly { signIn?: string }[] | undefined) {
  return presets && presets.some((preset) => preset.signIn === 'chatgpt');
}

/** Each vendor sign-in a build may leave out (crates/core/src/oauth.rs, `VENDOR_SIGN_INS`). */
const VENDOR_SIGN_INS = [
  { id: 'openai', name: 'ChatGPT', domains: ['openai.com', 'chatgpt.com'] },
  { id: 'anthropic', name: 'Claude', domains: ['claude.ai', 'claude.com', 'anthropic.com'] },
] as const;

export type VendorSignIn = (typeof VENDOR_SIGN_INS)[number];

/**
 * The vendor sign-in an OAuth sign-in is, by where it signs in (its
 * issuer, endpoints or code page), as the host's `oauth::left_out` knows
 * it; none for a sign-in of one's own.
 */
export function vendorOf(signIn: SignInConfig | undefined): VendorSignIn | undefined {
  if (!signIn) return undefined;
  const hosts = [
    signIn.issuer,
    signIn.endpoints?.authorization,
    signIn.endpoints?.token,
    signIn.endpoints?.revocation,
    signIn.codeRedirect,
  ].flatMap((url) => {
    try {
      return url ? [new URL(url).hostname.toLowerCase()] : [];
    } catch {
      return [];
    }
  });
  return VENDOR_SIGN_INS.find((vendor) =>
    hosts.some((host) =>
      vendor.domains.some((domain) => host === domain || host.endsWith(`.${domain}`)),
    ),
  );
}

let desktopSignIns: Promise<string[]> | undefined;
let desktopSignInsCache: readonly string[] | undefined;

/**
 * The vendor sign-ins this desktop build has its own commands for
 * (`vendor_sign_ins`, by `RIVER_PILOT_PROVIDER_SIGNIN`'s names), asked once; none
 * where it cannot say.
 */
export function desktopVendorSignIns(): Promise<string[]> {
  desktopSignIns ??= invoke<string[]>('vendor_sign_ins')
    .then(
      (list) => (Array.isArray(list) ? list : []),
      () => [],
    )
    .then((list) => {
      desktopSignInsCache = list;
      return list;
    });
  return desktopSignIns;
}

/**
 * The vendor sign-ins this desktop build offers (`desktopVendorSignIns`);
 * unknown while asked, which offers none yet. A host may offer one the
 * desktop leaves out, as either may be a build without it.
 */
export function useDesktopVendorSignIns(): readonly string[] | undefined {
  const [list, setList] = useState<readonly string[] | undefined>(desktopSignInsCache);
  useEffect(() => {
    let active = true;
    void desktopVendorSignIns().then((answer) => {
      if (active) setList(answer);
    });
    return () => {
      active = false;
    };
  }, []);
  return list;
}

/**
 * Whether to offer ChatGPT's sign-in: this desktop has its commands and the
 * host's presets offer it, as either may be a build without it. Unknown
 * while either is being asked, which offers nothing yet.
 */
export function useChatgptOffered(presets: readonly { signIn?: string }[] | undefined) {
  const desktop = useDesktopVendorSignIns();
  if (!desktop) return undefined;
  return desktop.includes('openai') ? offersChatgpt(presets) : false;
}

/**
 * The OAuth sign-in `account` (crates/core/src/oauth.rs): its status, kept
 * current by `river-pilot-sign-in` events, and its operations, while `enabled`.
 */
export function useSignIn(account: string, enabled = true) {
  const status = useCallback(() => invoke<ChatgptStatus>('sign_in_status', { account }), [account]);
  const run = useCallback(
    (operation: Operation, code?: string) =>
      invoke(operation === 'sign_out' ? 'sign_in_sign_out' : `sign_in_${operation}`, {
        account,
        ...(operation === 'code_finish' ? { code } : {}),
      }),
    [account],
  );
  return useAccount(status, run, 'river-pilot-sign-in', enabled);
}

function useAccount(
  read: () => Promise<ChatgptStatus>,
  run: (operation: Operation, code?: string) => Promise<unknown>,
  event: string,
  enabled = true,
) {
  const [status, setStatus] = useState<ChatgptStatus | null>(null);
  const [stale, setStale] = useState(false);
  const [phase, setPhase] = useState<Operation | null>(null);
  const [error, setError] = useState('');
  const busy = useRef(false);
  const requests = useRef({ generation: 0 });
  const refresh = useCallback(async () => {
    const current = ++requests.current.generation;
    // Keep the controls mounted, but don't pair the previous plan with a
    // new reading while the host confirms which account is signed in.
    if (read === chatgptStatus) setStale(true);
    const status = await read();
    if (current === requests.current.generation) {
      setStale(false);
      setStatus(status);
      setError('');
    }
  }, [read]);

  useEffect(() => {
    if (!enabled) return;
    const tracker = requests.current;
    let disposed = false;
    const update = () => {
      if (!disposed)
        void refresh().catch((error: unknown) => {
          if (!disposed) setError(String(error));
        });
    };
    const stops = [listen(event, update), listen('river-pilot-resync', update)];
    void Promise.all(stops)
      .then(update)
      .catch((error: unknown) => {
        if (!disposed) setError(String(error));
      });
    return () => {
      disposed = true;
      tracker.generation++;
      for (const stop of stops) void stop.then((unlisten) => unlisten()).catch(() => {});
    };
  }, [refresh, event, enabled]);

  /**
   * Runs `operation` (with the pasted `code`); its answer once it and the
   * refresh after it succeeded, else `undefined`.
   */
  const perform = async (operation: Operation, code?: string): Promise<unknown> => {
    if (busy.current) return undefined;
    busy.current = true;
    setPhase(operation);
    setError('');
    try {
      const answer = await run(operation, code);
      await refresh();
      return answer ?? null;
    } catch (error) {
      setError(String(error));
      return undefined;
    } finally {
      busy.current = false;
      setPhase(null);
    }
  };
  /** Runs `operation`; true once it and the refresh after it succeeded. */
  const act = async (operation: Operation): Promise<boolean> =>
    (await perform(operation)) !== undefined;
  return { status, phase, error, act, perform, stale };
}

type Account = ReturnType<typeof useAccount>;

/** An account's status and operations; `perform` runs those with an answer. */
export type ChatgptAccount = Omit<Account, 'perform' | 'stale'> & {
  perform?: Account['perform'];
  stale?: boolean;
};

export function readyChatgpt(account: ChatgptAccount) {
  const { status, phase } = account;
  return phase === null &&
    !account.stale &&
    !account.error &&
    status?.signedIn &&
    status.ready &&
    !status.pending &&
    !status.requiresReauth &&
    !status.unavailable
    ? status
    : undefined;
}

export function planName(plan?: string | null) {
  const name = plan?.trim();
  return name ? name[0].toLocaleUpperCase() + name.slice(1) : '';
}

// OpenAI's plan dashboard opens in the user's browser, not with Pilot's session.
const USAGE_URL = 'https://chatgpt.com/settings/usage';

export function ChatgptUsageLink() {
  return (
    <a
      href={USAGE_URL}
      rel="noopener noreferrer"
      onClick={(event) => {
        event.preventDefault();
        void openWebUrl(USAGE_URL).catch(reportUnscoped);
      }}
    >
      Manage usage in ChatGPT
    </a>
  );
}

export function ChatgptControls({
  account,
  connectLabel = 'Sign in with ChatGPT',
  heading = true,
}: {
  account: ChatgptAccount;
  connectLabel?: string;
  /** Names the account above its controls; off where its provider's name is already shown. */
  heading?: boolean;
}) {
  return (
    <AccountControls
      account={account}
      label="ChatGPT"
      connectLabel={connectLabel}
      heading={heading}
    />
  );
}

/** Sign-in controls for the OAuth account `account`, called `label`. */
export function SignInControls({
  account,
  label,
  heading = true,
}: {
  account: string;
  label: string;
  heading?: boolean;
}) {
  return (
    <AccountControls
      account={useSignIn(account)}
      label={label}
      connectLabel={`Sign in to ${label}`}
      heading={heading}
    />
  );
}

/** An account's state and its sign-in, sign-out and code sign-in, called `label`. */
export function AccountControls({
  account,
  label,
  connectLabel = `Sign in to ${label}`,
  heading = true,
}: {
  account: ChatgptAccount;
  label: string;
  connectLabel?: string;
  heading?: boolean;
}) {
  const { status, phase, error, act, perform } = account;
  const pending = status?.pending;
  const awaitingCode = !!(pending && status?.awaitingCode);
  // The page a code sign-in opened, to open again or copy to another device.
  const [codePage, setCodePage] = useState('');
  const safeCodePage = safeWebUrl(codePage);
  const [code, setCode] = useState('');
  const beginCode = async () => {
    const page = await perform?.('code_begin');
    if (typeof page !== 'string') return;
    setCodePage(page);
    setCode('');
    // A host without a browser is why this exists: the page may open on
    // another device, so failing to open it here is no error.
    void openWebUrl(page).catch(() => {});
  };
  const finishCode = async () => {
    if ((await perform?.('code_finish', code.trim())) !== undefined) setCode('');
  };
  // A sign-in the host's build leaves out offers nothing to do but say so.
  if (status?.unavailable)
    return (
      <section aria-label={`${label} account`}>
        {heading && <h3>{label}</h3>}
        <p className="muted" role="status">
          {status.unavailable}
        </p>
      </section>
    );
  // The block has its own words; what else went wrong shows beside them.
  const problem = error || (status?.appealUrl ? status.attemptError : status?.error);
  return (
    <section aria-label={`${label} account`} aria-busy={phase !== null}>
      {heading && <h3>{label}</h3>}
      <p className="muted" role="status">
        {phase === 'begin'
          ? 'Opening your browser…'
          : phase === 'sign_out'
            ? 'Signing out…'
            : phase === 'cancel'
              ? 'Canceling sign-in…'
              : phase === 'retry'
                ? 'Checking session…'
                : phase === 'code_begin'
                  ? 'Starting sign-in…'
                  : phase === 'code_finish'
                    ? 'Checking the code…'
                    : awaitingCode
                      ? `Sign in on the ${label} page, then paste the code it shows.`
                      : pending
                        ? 'Finish signing in in your browser.'
                        : status?.signedIn
                          ? [
                              status.signedInBy
                                ? `Signed in by ${status.signedInBy}`
                                : status.email ||
                                  (!heading && status.ready ? 'Account' : 'Signed in'),
                              (heading || !status.ready) && planName(status.plan),
                              status.ready
                                ? heading && 'Account ready'
                                : status.appealUrl
                                  ? 'Account blocked'
                                  : status.requiresReauth
                                    ? 'Session expired'
                                    : 'Account not ready',
                            ]
                              .filter(Boolean)
                              .join(' · ')
                          : status
                            ? `Connect your ${label} account.`
                            : 'Checking account…'}
      </p>
      {awaitingCode && (
        <>
          {codePage && (
            <p className="muted">
              The sign-in page:{' '}
              {safeCodePage ? (
                <>
                  <a
                    href={safeCodePage}
                    rel="noopener noreferrer"
                    onClick={(event) => {
                      event.preventDefault();
                      void openWebUrl(safeCodePage).catch(() => {});
                    }}
                  >
                    open it
                  </a>
                  , or open{' '}
                </>
              ) : (
                'open '
              )}
              <code className="selectable">{codePage}</code> on any device.
            </p>
          )}
          <label>
            <span>Code</span>
            <input
              aria-label={`${label} sign-in code`}
              value={code}
              spellCheck={false}
              autoComplete="off"
              disabled={phase !== null}
              onChange={(event) => setCode(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && code.trim()) void finishCode();
              }}
            />
          </label>
        </>
      )}
      <div className="row">
        {pending ? (
          <>
            {awaitingCode && (
              <button
                type="button"
                className="primary"
                disabled={phase !== null || !code.trim()}
                onClick={() => void finishCode()}
              >
                Finish sign-in
              </button>
            )}
            <button
              type="button"
              disabled={phase !== null}
              onClick={() => {
                void act('cancel');
              }}
            >
              Cancel sign-in
            </button>
          </>
        ) : (
          <>
            {(!status?.signedIn || status.requiresReauth) && (
              <button
                type="button"
                disabled={!status || phase !== null}
                onClick={() => {
                  void act('begin');
                }}
              >
                {status?.signedIn ? 'Sign in again' : connectLabel}
              </button>
            )}
            {status?.canRetry && status.requiresReauth && (
              <button
                type="button"
                disabled={phase !== null}
                onClick={() => {
                  void act('retry');
                }}
              >
                Try again
              </button>
            )}
            {(!status?.signedIn || status.requiresReauth) && status?.codeSignIn && (
              <button type="button" disabled={phase !== null} onClick={() => void beginCode()}>
                Sign in with a code
              </button>
            )}
            {status?.signedIn && (
              <button
                type="button"
                disabled={phase !== null}
                onClick={() => {
                  void act('sign_out');
                }}
              >
                Sign out
              </button>
            )}
          </>
        )}
      </div>
      {status?.appealUrl && !pending && (
        <AccountBlocked label={label} appealUrl={status.appealUrl} />
      )}
      {problem && (
        <ErrorDetails
          message={
            !error && status?.requiresReauth && !status.appealUrl
              ? status.canRetry
                ? `Your ${label} session expired. Try again or sign in again.`
                : `Your ${label} session expired. Sign in again.`
              : 'Couldn’t update your account. Try again.'
          }
          detail={problem}
        />
      )}
    </section>
  );
}
