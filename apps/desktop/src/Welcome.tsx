import { invoke } from '@tauri-apps/api/core';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { useSignIn } from './ChatgptControls';
import { SharingSwitch } from './ProviderSharing';
import { refreshSharing, useSharingOffers } from './sharingOffers';
import { SetupAppearance, SetupFrame } from './FirstRun';
import { ImportRecent, Or } from './ImportRecent';
import { useLaunchOffers } from './launchOffer';
import { darkInLight, OfferBrand, OfferTiles, offerColours } from './HowItWorks';
import { ProviderIcon } from './ProviderIcon';
import { accountOf, fromPreset, singleAccountProvider } from './ProviderSettings';
import type { Config, Offer, ProviderPreset } from './types';
import { report } from './report';
import { track } from './usage';

export interface WelcomeState {
  threadId: string | null;
  dismissed: boolean;
}

export async function checkConnection(
  request: () => Promise<unknown> = () =>
    invoke('backend', { method: 'welcome_connectivity', params: {} }),
  deadline = 15000,
) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      request(),
      new Promise<never>((_resolve, reject) => {
        timer = setTimeout(
          () => reject(new Error('Provider connection checks timed out. Try again.')),
          deadline,
        );
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

/**
 * The configuration patch that sets `preset` up: its sign-in and, ahead of
 * the providers already listed, its providers, unless a provider already
 * uses that sign-in. Empty when there is nothing to add. The host lists only
 * providers that are set up (`crate::provider::settle`), so none that still
 * needs a key or a sign-in is saved with it.
 */
export function firstRunPatch(preset: ProviderPreset, config: Config): Record<string, unknown> {
  const patch: Record<string, unknown> = {};
  const account = preset.signIn;
  if (account && preset.oauth && !config.signIns?.[account])
    patch.signIns = { [account]: preset.oauth };
  const credential = account ? `session:${account}` : '';
  if (!config.providers.some((provider) => credential && provider.credential === credential))
    patch.providers = [...fromPreset(preset, config.providers, {}), ...config.providers];
  return patch;
}

/** Both setup screens must sign in to the same account they checked before adding providers. */
export async function setUpSignIn(
  preset: ProviderPreset,
  config: Config,
  setUp: (patch: Record<string, unknown>) => Promise<void>,
) {
  const existing = singleAccountProvider(preset, config.providers);
  const target = existing ? { ...preset, signIn: accountOf(existing) } : preset;
  const patch = firstRunPatch(target, config);
  if (Object.keys(patch).length) await setUp(patch);
  return target;
}

type Connection = { key: string; state: 'ready' | 'failed' };

/** The sign-in preset the person chose at first run. */
type Choice = { kind: 'sign-in'; preset: ProviderPreset };

/**
 * First-run setup: a choice between each preset offered at first run
 * (`firstRun`) and the person's own providers, neither chosen for them, then
 * a check that a configured provider answers. One's own are added in "Add
 * provider", opened over the wizard. Either choice only adds providers:
 * Settings adds the rest, side by side, whichever came first.
 */
export function Welcome({
  config,
  presets,
  addProvider,
  providers,
  setUp,
  startFirstThread,
  dismiss,
  prepare,
}: {
  prepare?: string;
  config: Config;
  /** Every preset; those marked `firstRun` are offered. Absent while they load. */
  presets: ProviderPreset[] | undefined;
  /** Opens "Add provider" over the wizard, with no Settings under it. */
  addProvider(): void;
  /** Opens the provider settings, to see to a provider there already is. */
  providers(): void;
  /** Applies a configuration patch. */
  setUp(patch: Record<string, unknown>): Promise<void>;
  /** Opens the first thread, empty, for the person's own first task; false when none opened. */
  startFirstThread(): Promise<boolean>;
  dismiss(): Promise<void>;
}) {
  const [choice, setChoice] = useState<Choice>();
  // The providers there were when "Add provider" was opened from here. Opening it chooses
  // nothing: the step goes on only once it has added one, and looking and closing it again
  // leaves the choice as it was.
  const [seen, setSeen] = useState<string[]>();
  const [choosing, setChoosing] = useState(false);
  const chooseAgain = () => {
    setChoice(undefined);
    setSeen(undefined);
    setChoosing(true);
  };
  const own = !!seen && config.providers.some((provider) => !seen.includes(provider.id));
  const choose = useChoose({
    presets: (presets ?? []).filter((preset) => preset.firstRun && preset.signIn),
    // The first few providers one brings a key for, whose logos stand for the rest.
    keyed: (presets ?? [])
      .filter((preset) => preset.connect === 'key' && preset.icon)
      .sort((a, b) => a.order - b.order)
      .slice(0, 3),
    config,
    setUp,
    chose: setChoice,
    addOwn: () => {
      track({ event: 'setup_connect_chosen', choice: 'own_provider' });
      setSeen(config.providers.map((provider) => provider.id));
      addProvider();
    },
  });
  if (choice?.kind === 'sign-in')
    return (
      <SignInWelcome
        key={choice.preset.id}
        preset={choice.preset}
        config={config}
        providers={providers}
        back={chooseAgain}
        prepare={prepare}
        startFirstThread={startFirstThread}
        dismiss={dismiss}
      />
    );
  return (
    <Online
      config={config}
      online={own}
      // Back from the check of a provider just added is back to the choice.
      back={chooseAgain}
      prepare={prepare}
      choosing={choosing && !own}
      resume={() => setChoosing(false)}
      dismiss={dismiss}
      startFirstThread={startFirstThread}
      providers={providers}
      choose={choose}
      later
    />
  );
}

/**
 * The first step: each first-run sign-in, the step's main button, beside the
 * person's own providers.
 */
function useChoose({
  presets,
  keyed,
  config,
  setUp,
  chose,
  addOwn,
}: {
  presets: ProviderPreset[];
  keyed: ProviderPreset[];
  config: Config;
  setUp(patch: Record<string, unknown>): Promise<void>;
  chose(choice: Choice): void;
  /** Opens "Add provider", to add one's own or only to see what there is. */
  addOwn(): void;
}): Step {
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const signIn = async (preset: ProviderPreset) => {
    setBusy(preset.id);
    setError('');
    try {
      const signIn = await setUpSignIn(preset, config, setUp);
      track({ event: 'setup_connect_chosen', choice: 'sign_in' });
      chose({ kind: 'sign-in', preset: signIn });
    } catch (error) {
      setError(String(error));
    } finally {
      setBusy('');
    }
  };
  // A sign-in whose service offers something for signing up is promoted in a card of its own,
  // its button in it, while the service says the offer is on (`launchOffer.ts`); while it is
  // off, or not known yet, the card the offer gives for then, without the offer; the rest stay
  // in the row.
  const { card: cardOffer } = useLaunchOffers(presets);
  const promoted = presets.flatMap((preset) => {
    const offer = cardOffer(preset);
    return offer ? [{ preset, offer }] : [];
  });
  const signInButton = (preset: ProviderPreset, label = `Sign in to ${preset.name}`) => (
    <button
      key={preset.id}
      className="primary"
      disabled={!!busy}
      onClick={() => void signIn(preset)}
    >
      {label}
    </button>
  );
  return {
    title: error ? 'Let’s try again.' : 'Connect a provider',
    // What the two ways are: the accounts offered here, by their own names, or one's own.
    subtitle: busy
      ? 'Setting up…'
      : presets.length
        ? `Use ${presets.map((preset) => preset.name).join(' or ')} to connect to ${
            (presets.length === 1 && cardOffer(presets[0])?.serves) || 'models'
          }, or use your own providers.`
        : 'Connect to models with your own providers.',
    // The offers, then an "or" before the other ways.
    lead: promoted.length ? (
      <>
        {promoted.map(({ preset, offer }) => (
          <OfferCard key={preset.id} preset={preset} offer={offer}>
            {signInButton(preset, offer.cta || undefined)}
          </OfferCard>
        ))}
        <Or />
      </>
    ) : undefined,
    detail: error,
    busy: !!busy,
    buttons: (
      <>
        {presets.filter((preset) => !cardOffer(preset)).map((preset) => signInButton(preset))}
        <button className="setup-own" disabled={!!busy} onClick={addOwn}>
          <Facepile presets={keyed} />
          Use your own providers
        </button>
      </>
    ),
  };
}

/**
 * Signing in to a first-run preset's account: the browser step, then the
 * same connection check as for your own providers.
 */
function SignInWelcome({
  preset,
  config,
  providers,
  back,
  prepare,
  startFirstThread,
  dismiss,
}: {
  preset: ProviderPreset;
  config: Config;
  providers(): void;
  /** Back to the choice of how to use models. */
  back(): void;
  prepare?: string;
  startFirstThread(): Promise<boolean>;
  dismiss(): Promise<void>;
}) {
  const account = useSignIn(preset.signIn!);
  const { status, phase, act } = account;
  const asked = useRef(false);
  const ready = !!status?.signedIn && status.ready;
  // The first known state decides, once, whether to open the browser: not
  // when the account is signed in or a sign-in is already under way. Any
  // later attempt is the user's, from the retry step.
  useEffect(() => {
    if (asked.current || !status) return;
    asked.current = true;
    if (!ready && !status.pending) void act('begin');
  }, [status, ready, act]);
  const pending =
    !ready && (status ? status.pending || phase === 'begin' : !account.error || phase === 'begin');
  const failure = account.error || status?.error || '';
  // Cancel goes back only once the attempt is cancelled; a failed cancel
  // stays here and says why.
  const cancel = async () => {
    if (await act('cancel')) back();
  };
  return (
    <Online
      config={config}
      online={ready}
      dismiss={dismiss}
      startFirstThread={startFirstThread}
      providers={providers}
      account={preset.signIn}
      // While the browser has the sign-in, going back cancels it first.
      back={pending ? () => void cancel() : back}
      prepare={prepare}
      choose={{
        title: pending ? 'Check your browser.' : 'Let’s try again.',
        subtitle: pending
          ? `Finish signing in to ${preset.name} to continue.`
          : `Signing in to ${preset.name} didn’t finish.`,
        detail: pending ? account.error : failure,
        busy: pending || phase !== null,
        buttons: pending ? (
          <button disabled={phase !== null} onClick={() => void cancel()}>
            Cancel
          </button>
        ) : (
          <button disabled={phase !== null} onClick={() => void act('begin')}>
            Sign in to {preset.name}
          </button>
        ),
      }}
    />
  );
}

interface Step {
  title: string;
  subtitle: string;
  detail: string;
  /** What comes before the step's buttons, such as an offer for signing up. */
  lead?: ReactNode;
  /** Work under way on this step (setting up, signing in). */
  busy?: boolean;
  buttons: ReactNode;
}

/**
 * The panel: the step before going online (`choose`) until `online`, then
 * the connection check. A check runs throughout, so a provider that already
 * answers can go straight to Appearance.
 */
function Online({
  config,
  online,
  choose,
  back,
  prepare,
  choosing,
  resume,
  account,
  providers,
  later = false,
  startFirstThread,
  dismiss,
}: {
  config: Config;
  online: boolean;
  choose: Step;
  back(): void;
  prepare?: string;
  choosing?: boolean;
  resume?(): void;
  account?: string;
  providers(): void;
  /** The choice can be put off: setup ends with no provider, to add one later. */
  later?: boolean;
  startFirstThread(): Promise<boolean>;
  dismiss(): Promise<void>;
}) {
  const [connection, setConnection] = useState<Connection>();
  const [error, setError] = useState('');
  const [attempt, setAttempt] = useState(0);
  const [starting, setStarting] = useState(false);
  const key = JSON.stringify([
    config.defaultModel,
    config.models,
    config.providers,
    config.signIns,
    account,
    online,
    attempt,
  ]);
  // A sign-in can finish while the previous account's offers are still on
  // screen. Wait for a fresh read before checking the new connection.
  const offers = useSharingOffers();
  const [read, setRead] = useState('');
  const signingIn = !!account && !online;
  const needsRead = !!account || config.providers.some((p) => p.credential.startsWith('session:'));
  useEffect(() => {
    if (!needsRead || signingIn) return;
    let active = true;
    void checkConnection(refreshSharing).then(
      () => {
        if (active) setRead(key);
      },
      (reason: unknown) => {
        if (!active) return;
        void report(reason);
        setError('We couldn’t check your data sharing settings.');
      },
    );
    return () => {
      active = false;
    };
  }, [key, needsRead, signingIn]);
  const reading = needsRead && read !== key;
  // On reopening setup there may be several providers. Ask about the
  // default model's account first, even if another provider already works.
  const pending = offers?.filter(
    (offer) =>
      offer.offered &&
      !offer.enabled &&
      offer.required !== false &&
      (account
        ? offer.account === account
        : config.providers.some((p) => p.credential === `session:${offer.account}`)),
  );
  const preferred = config.providers.find((p) => config.defaultModel.startsWith(`${p.id}/`));
  const sharing =
    !reading &&
    !signingIn &&
    (pending?.find((offer) => preferred?.credential === `session:${offer.account}`) ??
      pending?.[0]);
  const blocked = signingIn || reading || !!sharing;
  useEffect(() => {
    if (blocked) return;
    let active = true;
    void checkConnection().then(
      () => {
        if (active) setConnection({ key, state: 'ready' });
      },
      (error: unknown) => {
        if (!active) return;
        setConnection({ key, state: 'failed' });
        // Why the check failed is not the person's to read here: the step says what to do.
        void report(error);
      },
    );
    return () => {
      active = false;
    };
  }, [key, blocked]);
  const current = !blocked && connection?.key === key ? connection : undefined;
  const checking = !current && !signingIn && !error;
  // A check that fails never holds setup: the provider chosen goes on to the first thread,
  // where a thread says itself what is wrong, and with none chosen the choice stands.
  const connected = current?.state === 'ready' || (online && current?.state === 'failed');
  const [stage, setStage] = useState<'connect' | 'later' | 'first'>('connect');
  const ready = connected && !choosing;
  // A service that is not live yet, or a key to add later, need not hold setup.
  const continueAnyway = () => setStage('later');
  const finishLater = () => {
    track({ event: 'setup_finished', how: 'later' });
    void dismiss().catch((reason: unknown) => setError(String(reason)));
  };
  const start = async () => {
    if (starting) return;
    setStarting(true);
    setError('');
    try {
      if (await startFirstThread()) {
        track({ event: 'setup_finished', how: 'first_thread' });
        await dismiss();
      }
    } catch (error) {
      setError(String(error));
    } finally {
      setStarting(false);
    }
  };
  if (!error && (stage === 'later' || (ready && stage !== 'first')))
    return (
      <SetupAppearance
        prepare={prepare}
        back={() => {
          setStage('connect');
          if (stage !== 'later') back();
        }}
        next={stage === 'later' ? finishLater : () => setStage('first')}
      />
    );
  if (sharing && !error)
    return (
      <SetupFrame
        step="Connect"
        label="Welcome setup"
        className="welcome-setup"
        back={online ? back : undefined}
      >
        <h2>Data sharing</h2>
        <p className="first-run-what">
          Your plan with {sharing.name} requires data sharing. You can change this in Settings →
          Privacy.
        </p>
        <SharingSwitch
          key={`${sharing.account}:${sharing.signIn}`}
          offer={sharing}
          later={continueAnyway}
        />
      </SetupFrame>
    );
  const step: Step = error
    ? {
        title: 'One more try.',
        subtitle: 'Setup couldn’t finish. Try again.',
        detail: error,
        buttons: null,
      }
    : ready
      ? {
          title: current?.state === 'ready' ? 'You’re ready' : 'Start a thread',
          subtitle:
            current?.state === 'ready'
              ? ''
              : 'We couldn’t check your connection. You can still open a thread and try it there.',
          detail: '',
          buttons: null,
        }
      : !online
        ? choose
        : {
            title: 'Getting you online…',
            subtitle: 'Checking your configured providers.',
            detail: '',
            buttons: null,
          };
  return (
    <SetupFrame
      step={ready ? 'First thread' : 'Connect'}
      label="Welcome setup"
      className="welcome-setup"
      busy={checking || starting || !!step.busy}
      back={ready && !error ? () => setStage('connect') : online || account ? back : undefined}
    >
      <h2>{step.title}</h2>
      {step.subtitle && (
        <p className="first-run-what" role="status">
          {step.subtitle}
        </p>
      )}
      {!(online || ready || error) && step.lead}
      {ready && !error ? (
        <ImportRecent
          start={start}
          starting={starting}
          finished={() => {
            track({ event: 'setup_finished', how: 'import' });
            void dismiss().catch((reason: unknown) => setError(String(reason)));
          }}
        />
      ) : (
        <div className="row">
          {error ? (
            <>
              <button
                className="primary"
                onClick={() => {
                  setError('');
                  setAttempt((value) => value + 1);
                }}
              >
                Try again
              </button>
              <button
                onClick={() => {
                  providers();
                }}
              >
                Settings
              </button>
            </>
          ) : (
            !online && (
              <>
                {step.buttons}
                {connected && choosing ? (
                  <button className="primary" onClick={resume}>
                    Continue
                  </button>
                ) : (
                  later && (
                    <button className="link" disabled={step.busy} onClick={continueAnyway}>
                      Set up later
                    </button>
                  )
                )}
              </>
            )
          )}
        </div>
      )}
      {step.detail && <p className="setup-said">{step.detail}</p>}
    </SetupFrame>
  );
}

/**
 * What a sign-in preset's service gives an account that signs up, promoted: its mark and its
 * label over the headline and its line, with the way to sign in (`children`).
 */
export function OfferCard({
  preset,
  offer,
  children,
}: {
  preset: ProviderPreset;
  offer: Offer;
  children?: ReactNode;
}) {
  const { badge, title, text } = offer;
  return (
    <section
      className="setup-offer"
      aria-label={title}
      style={offerColours(offer)}
      data-branded={!!offer.ground?.length || undefined}
      data-dark-light={darkInLight(offer) || undefined}
    >
      <OfferTiles preset={preset} />
      <div className="setup-offer-head">
        <OfferBrand preset={preset} offer={offer} />
        {badge && <span className="setup-offer-badge">{badge}</span>}
      </div>
      <strong className="setup-offer-title">{title}</strong>
      <p className="setup-offer-text">{text}</p>
      {children && <div className="setup-offer-action">{children}</div>}
    </section>
  );
}

/** Providers' logos, overlapping, standing for what a choice offers. */
function Facepile({ presets }: { presets: ProviderPreset[] }) {
  if (!presets.length) return null;
  return (
    <span className="setup-facepile" aria-hidden="true">
      {presets.map((preset) => (
        <ProviderIcon key={preset.id} preset={preset} name={preset.name} />
      ))}
    </span>
  );
}
