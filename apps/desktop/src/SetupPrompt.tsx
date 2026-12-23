import { createContext, useEffect, useRef, useState } from 'react';
import {
  AccountBlocked,
  useDesktopVendorSignIns,
  useSignIn,
  vendorOf,
  type ChatgptAccount,
} from './ChatgptControls';
import type { Availability } from './model-availability';
import { PresetNotice } from './ProviderSettings';
import { setUpSignIn } from './Welcome';
import type { Config, ProviderPreset } from './types';

/**
 * Whether River Pilot has no model it can use, so the setup prompt is called for,
 * and a way to show it again after it was put away: a send's error names it.
 */
export const ProviderSetup = createContext<{
  needed: boolean;
  open(): void;
  openBilling?(providerId: string): void;
}>({
  needed: false,
  open() {},
});

/**
 * Whether an error is one a provider's setup answers: none set up, none
 * serving the model, or a sign-in it waits for, as the host words them
 * (`Catalog::route` and `Accounts::require_ready` in crates/core/src/providers.rs).
 */
export function setupError(text: string): boolean {
  return /No model provider is configured|No provider lists the model|Sign in to .+ to use this provider|No sign-in named/.test(
    text,
  );
}

/**
 * Whether River Pilot has no model it can use, once first run is over: the host
 * serves neither the default nor a model in its place (`answer`, from
 * `model_availability`), or, from a daemon too old to `ask`, no provider is
 * set up at all.
 */
export function needsSetup({
  welcomeDismissed,
  ask,
  answer,
  providers,
}: {
  welcomeDismissed: boolean;
  ask: boolean;
  answer: Availability | undefined;
  providers: number;
}): boolean {
  if (!welcomeDismissed) return false;
  return ask ? answer?.available === false && !answer.default : providers === 0;
}

/**
 * The presets the setup prompt offers to sign in to, in the build's own
 * order: those that sign in, which this desktop and its host both have.
 */
export function setupPresets(
  presets: readonly ProviderPreset[],
  chatgptOffered: boolean,
  desktopSignIns: readonly string[],
): ProviderPreset[] {
  return presets.filter((preset) => {
    if (preset.connect !== 'sign-in' || !preset.signIn) return false;
    if (preset.signIn === 'chatgpt') return chatgptOffered;
    const vendor = vendorOf(preset.oauth);
    return !vendor || desktopSignIns.includes(vendor.id);
  });
}

/**
 * The card River Pilot shows at launch while it has no model it can use, as after
 * installing over an older build whose store skips first run: each preset
 * there is to sign in to, one click each, and the providers of one's own.
 * It never blocks the window; put away, it comes back at the next launch
 * while nothing is set up.
 */
export function SetupPrompt({
  config,
  presets,
  needed,
  waiting,
  blocked,
  chatgpt,
  chatgptOffered,
  setUp,
  providers,
  started,
  released,
  dismiss,
  fail,
}: {
  config: Config;
  presets: readonly ProviderPreset[];
  /** Whether River Pilot still has no model it can use (`needsSetup`). */
  needed: boolean;
  /** The sign-ins configured providers wait for, by name. */
  waiting: readonly string[];
  blocked?: Availability['blocked'];
  /** The ChatGPT account, whose sign-in has its own commands. */
  chatgpt: ChatgptAccount;
  chatgptOffered: boolean;
  /** Applies a configuration patch. */
  setUp(patch: Record<string, unknown>): Promise<void>;
  /** Opens the provider settings. */
  providers(): void;
  /** A sign-in begun here: the prompt stays until it is released. */
  started(): void;
  /**
   * No sign-in begun here holds the prompt any more: it is done and River Pilot
   * has a model to use, it was cancelled or failed, or Settings takes over.
   */
  released(): void;
  dismiss(): void;
  fail(error: unknown): void;
}) {
  const desktopSignIns = useDesktopVendorSignIns();
  const [chosen, setChosen] = useState<ProviderPreset>();
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const offered = setupPresets(presets, chatgptOffered, desktopSignIns ?? []);
  const choose = async (preset: ProviderPreset) => {
    started();
    setBusy(preset.id);
    setError('');
    try {
      setChosen(await setUpSignIn(preset, config, setUp));
    } catch (error) {
      setError(String(error));
      released();
    } finally {
      setBusy('');
    }
  };
  const back = () => {
    setChosen(undefined);
    released();
  };
  return (
    <section className="setup-prompt" aria-label="Set up a model provider" aria-busy={!!busy}>
      <h3>Set up a model provider</h3>
      {chosen ? (
        chosen.signIn === 'chatgpt' ? (
          <PendingSignIn
            account={chatgpt}
            label={chosen.name}
            needed={needed}
            back={back}
            finished={released}
          />
        ) : (
          <OAuthSignIn
            account={chosen.signIn!}
            label={chosen.name}
            needed={needed}
            back={back}
            finished={released}
          />
        )
      ) : (
        <>
          <p>
            River Pilot has no model it can use yet.
            {waiting.length > 0 &&
              ` ${waiting.join(', ')} ${waiting.length > 1 ? 'wait' : 'waits'} for a sign-in.`}{' '}
            Sign in, or add a provider of your own.
          </p>
          {blocked?.map((account) => (
            <AccountBlocked key={account.label} {...account} />
          ))}
          <div className="setup-choices">
            {offered.map((preset) => (
              <div key={preset.id} className="setup-choice">
                <button
                  disabled={!!busy}
                  aria-busy={busy === preset.id}
                  onClick={() => void choose(preset)}
                >
                  Sign in to {preset.name}
                </button>
                {/* What to know first, as Settings says it. */}
                <PresetNotice preset={preset} fail={fail} />
              </div>
            ))}
            <button
              disabled={!!busy}
              onClick={() => {
                released();
                providers();
              }}
            >
              Other providers…
            </button>
          </div>
          {error && <p role="alert">{error}</p>}
        </>
      )}
      <div className="row">
        <button onClick={dismiss}>Not now</button>
      </div>
    </section>
  );
}

function OAuthSignIn(props: {
  account: string;
  label: string;
  needed: boolean;
  back(): void;
  finished(): void;
}) {
  return <PendingSignIn {...props} account={useSignIn(props.account)} />;
}

/**
 * Signing in to the account a preset uses: the browser opens once, as the
 * click asked, and the card says where the sign-in stands. Once the account
 * is ready the host lists its models and the card goes.
 */
function PendingSignIn({
  account,
  label,
  needed,
  back,
  finished,
}: {
  account: ChatgptAccount;
  label: string;
  needed: boolean;
  back(): void;
  finished(): void;
}) {
  const { status, phase, error, act } = account;
  const asked = useRef(false);
  const ready = !!status?.signedIn && status.ready;
  // The first known state decides, once, whether to open the browser: not
  // when the account is signed in or a sign-in is already under way.
  useEffect(() => {
    if (asked.current || !status) return;
    asked.current = true;
    if (!ready && !status.pending) void act('begin');
  }, [status, ready, act]);
  // Done once signed in and the host has a model to use: its models listed.
  useEffect(() => {
    if (ready && !needed) finished();
  }, [ready, needed, finished]);
  const pending = !ready && (status ? status.pending || phase === 'begin' : !error);
  const failure = error || status?.error || '';
  if (ready) return <p role="status">Signed in to {label}. Loading its models…</p>;
  if (pending)
    return (
      <>
        <p role="status">Finish signing in to {label} in your browser.</p>
        <div className="setup-choices">
          <button
            disabled={phase !== null}
            onClick={() => {
              void act('cancel').then((cancelled) => cancelled && back());
            }}
          >
            Cancel
          </button>
        </div>
      </>
    );
  return (
    <>
      <p role="status">Signing in to {label} didn’t finish.</p>
      {failure && <p role="alert">{failure}</p>}
      <div className="setup-choices">
        <button disabled={phase !== null} onClick={() => void act('begin')}>
          Sign in to {label}
        </button>
        <button onClick={back}>Back</button>
      </div>
    </>
  );
}
