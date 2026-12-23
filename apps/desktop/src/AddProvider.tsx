import { openWebUrl, safeWebUrl } from './openLink';
import {
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from 'react';
import { AccountBlocked, type ChatgptAccount, useSignIn } from './ChatgptControls';
import { ErrorDetails } from './ErrorDetails';
import { claimEscape } from './hooks';
import { imeKey } from './keys';
import { checkProvider, hostOf, modelCount, problemOf, problemText } from './providerCheck';
import { ProviderIcon } from './ProviderIcon';
import {
  API_LABELS,
  PresetNotice,
  type PresetChoice,
  accountLabels,
  fromPreset,
  groupModels,
  presetAccount,
  presetEnv,
  presetSignIn,
  singleAccountProvider,
} from './ProviderSettings';
import { track } from './usage';
import type { ModelList, ProviderApi, ProviderConfig, ProviderPreset, SignInConfig } from './types';

/** How the picker groups presets, in this order: by how one connects. */
const SECTIONS: [ProviderPreset['connect'], string][] = [
  ['sign-in', 'Sign in with an account'],
  ['key', 'Use an API key'],
  ['local', 'Run on this computer'],
  ['custom', 'Other'],
];

/** What the picker calls a preset: a custom server says what it must speak. */
export function pickerName(preset: ProviderPreset): string {
  return preset.connect === 'custom' ? `${preset.name} (OpenAI-compatible)` : preset.name;
}

/**
 * The presets that match every one of `terms`, best first: by the start of
 * their name, then a word in it, then their id, then what they say of
 * themselves (`Gemini` finds Google). Within each, the host's order.
 */
export function search(presets: readonly ProviderPreset[], terms: readonly string[]) {
  const rank = (preset: ProviderPreset) => {
    const name = pickerName(preset).toLowerCase();
    const words = name.split(/[\s()·-]+/);
    const section = SECTIONS.find(([connect]) => connect === preset.connect)?.[1] ?? '';
    const about = `${name} ${preset.id} ${preset.description} ${section}`.toLowerCase();
    if (!terms.every((term) => about.includes(term))) return -1;
    if (name.startsWith(terms[0]) && terms.every((term) => name.includes(term))) return 0;
    if (terms.every((term) => words.some((word) => word.startsWith(term)))) return 1;
    if (terms.every((term) => `${name} ${preset.id}`.includes(term))) return 2;
    return 3;
  };
  return presets
    .map((preset, order) => ({ preset, order, rank: rank(preset) }))
    .filter((entry) => entry.rank >= 0)
    .sort((a, b) => a.rank - b.rank || a.order - b.order)
    .map((entry) => entry.preset);
}

/** Whether a provider of `preset` is set up already. */
function added(preset: ProviderPreset, providers: readonly ProviderConfig[]): boolean {
  return providers.some((provider) => provider.preset === preset.id);
}

/** `url` without a trailing slash, to compare one server's addresses. */
function sameServer(a: string, b: string): boolean {
  const trim = (url: string) => url.trim().replace(/\/+$/, '').toLowerCase();
  return trim(a) === trim(b);
}

/** A custom server's name until one is given: its host, without `www.` or `api.`. */
export function serverName(baseUrl: string): string {
  try {
    const url = new URL(baseUrl.trim());
    if (url.hostname === 'localhost' || /^[\d.]+$|^\[/.test(url.hostname)) return url.host;
    return url.hostname.replace(/^(www|api)\./, '');
  } catch {
    return '';
  }
}

function isHttpUrl(text: string): boolean {
  try {
    const url = new URL(text.trim());
    return url.protocol === 'http:' || url.protocol === 'https:';
  } catch {
    return false;
  }
}

export interface AddProviderProps {
  /** The presets this host and desktop can add, in the host's order. */
  presets: ProviderPreset[];
  /** The providers there are. */
  providers: readonly ProviderConfig[];
  signIns: Readonly<Record<string, SignInConfig>>;
  chatgpt: ChatgptAccount;
  /** Whether the host checks a provider before it is added (`check_provider`). */
  canCheck: boolean;
  /** The model list, to count a signed-in provider's models. */
  models: ModelList | undefined;
  /** Providers whose models are being listed after a sign-in. */
  loading?: readonly string[];
  /** Saves `providers` after the ones there are, and `signIn` before them; true once saved. */
  add(
    providers: ProviderConfig[],
    signIn?: { account: string; config: SignInConfig },
  ): Promise<boolean>;
  /** Takes back providers `add` saved, by id; true once saved. */
  remove(ids: readonly string[]): Promise<boolean>;
  /** Closes the sheet on the row of the provider `id` leads. */
  show(id: string, source: 'existing' | 'added'): void;
  close(): void;
  fail(error: unknown): void;
}

/**
 * "Add provider": a sheet over Settings that lists the presets, searchable
 * and grouped by how one connects, then connects the one chosen. A sign-in
 * goes straight to the browser; a key, a local server or a custom one is
 * checked by listing its models before it is saved. Escape goes back a step.
 */
export function AddProvider(props: AddProviderProps) {
  const { close } = props;
  const dialog = useRef<HTMLDialogElement>(null);
  const [chosen, setChosen] = useState<ProviderPreset | null>(null);
  const [note, setNote] = useState('');
  // What Escape and closing the sheet do: the step under way says, as it
  // owns what is under way (a check to drop, a sign-in to take back).
  const step = useRef<StepHandlers>({ escape: close, dismiss: close });
  const register = useCallback((handlers: StepHandlers) => {
    step.current = handlers;
  }, []);
  const dismiss = useCallback(() => step.current.dismiss(), []);
  useEffect(() => {
    // Escape is the sheet's while it is open, wherever the focus is: this
    // listener runs before Settings' own, which would close Settings.
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !imeKey(event) && claimEscape(event)) step.current.escape();
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, []);
  useEffect(() => {
    const element = dialog.current!;
    if (typeof element.showModal === 'function' && !element.open) element.showModal();
    else element.setAttribute('open', '');
    // Opening a modal dialog focuses its first control, the close button: the search goes first.
    element.querySelector<HTMLElement>('[data-autofocus]')?.focus();
    return () => {
      if (typeof element.close === 'function') element.close();
    };
  }, []);
  const choose = (preset: ProviderPreset) => {
    setNote('');
    const existing = singleAccountProvider(preset, props.providers);
    if (existing) props.show(existing.id, 'existing');
    else setChosen(preset);
  };
  const back = (message = '') => {
    setChosen(null);
    setNote(message);
  };
  return (
    <dialog
      ref={dialog}
      className="modal add-provider"
      aria-labelledby="add-provider-title"
      onCancel={(event) => event.preventDefault()}
      onClick={(event) => {
        // A click on the dimmed window around the sheet, not in it.
        if (event.target === event.currentTarget) dismiss();
      }}
    >
      <div className="add-provider-body">
        {!chosen ? (
          <Picker
            presets={props.presets}
            providers={props.providers}
            note={note}
            choose={choose}
            close={close}
            register={register}
          />
        ) : chosen.connect === 'sign-in' ? (
          <SignInStep
            key={chosen.id}
            {...props}
            preset={chosen}
            back={back}
            register={register}
            dismiss={dismiss}
          />
        ) : (
          <ConnectStep
            key={chosen.id}
            {...props}
            preset={chosen}
            back={back}
            register={register}
            dismiss={dismiss}
          />
        )}
      </div>
    </dialog>
  );
}

/**
 * The picker's list with nothing to choose: every preset under how one connects, as "Add
 * provider" lists them. The setup wizard shows it as a picture of what can be used.
 */
export function PresetGallery({ presets }: { presets: readonly ProviderPreset[] }) {
  return (
    <div className="add-provider-list">
      {SECTIONS.map(([connect, title]) => {
        const listed = presets.filter((preset) => preset.connect === connect);
        if (!listed.length) return null;
        return (
          <div key={title}>
            <h3 className="add-provider-section">{title}</h3>
            {listed.map((preset) => (
              <div key={preset.id} className="add-provider-option">
                <ProviderIcon preset={preset} name={preset.name} />
                <span className="add-provider-option-text">
                  <span className="add-provider-option-name">{pickerName(preset)}</span>
                  <span className="muted">{preset.description}</span>
                </span>
              </div>
            ))}
          </div>
        );
      })}
    </div>
  );
}

/** What Escape does while a step shows, and what closing the sheet does. */
interface StepHandlers {
  escape(): void;
  dismiss(): void;
}

/**
 * Runs `run` when the component that calls it goes for good: not on the
 * unmount StrictMode rehearses, which mounts it again at once.
 */
function useUnmount(run: () => void) {
  const latest = useRef(run);
  const live = useRef(false);
  useEffect(() => {
    latest.current = run;
  });
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
      // A rehearsal mounts it again before this runs.
      queueMicrotask(() => {
        if (!live.current) latest.current();
      });
    };
  }, []);
}

/** Makes the step that calls it the one Escape and closing the sheet ask. */
function useStep(register: (handlers: StepHandlers) => void, handlers: StepHandlers) {
  const latest = useRef(handlers);
  useEffect(() => {
    latest.current = handlers;
  });
  useEffect(() => {
    register({ escape: () => latest.current.escape(), dismiss: () => latest.current.dismiss() });
  }, [register]);
}

function Header({
  title,
  preset,
  back,
  busy = false,
  close,
}: {
  title: string;
  preset?: ProviderPreset;
  back?: () => void;
  /** Work under way that going back would leave behind. */
  busy?: boolean;
  close(): void;
}) {
  return (
    <header className="add-provider-head">
      {back && (
        <button
          type="button"
          className="add-provider-back"
          aria-label="Back"
          disabled={busy}
          onClick={back}
        >
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path d="M10 4l-4 4 4 4" />
          </svg>
        </button>
      )}
      {preset && <ProviderIcon preset={preset} name={preset.name} />}
      <h2 id="add-provider-title">{title}</h2>
      <button type="button" className="add-provider-close" aria-label="Close" onClick={close}>
        ×
      </button>
    </header>
  );
}

function Picker({
  presets,
  providers,
  note,
  choose,
  close,
  register,
}: {
  presets: ProviderPreset[];
  providers: readonly ProviderConfig[];
  note: string;
  choose(preset: ProviderPreset): void;
  close(): void;
  register(handlers: StepHandlers): void;
}) {
  const [query, setQuery] = useState('');
  const [active, setActive] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const searchBox = useRef<HTMLInputElement>(null);
  const ids = useId();
  useStep(register, {
    escape: () => {
      if (query) setQuery('');
      else close();
    },
    dismiss: close,
  });
  // Back from a step, the search has the focus again.
  useEffect(() => searchBox.current?.focus(), []);
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  // Grouped by how one connects; a search lists what matches best first.
  const sections = terms.length
    ? [{ title: '', presets: search(presets, terms) }]
    : SECTIONS.map(([connect, title]) => ({
        title,
        presets: presets.filter((preset) => preset.connect === connect),
      }));
  const shownSections = sections.filter((section) => section.presets.length > 0);
  const shown = shownSections.flatMap((section) => section.presets);
  const current = Math.min(active, shown.length - 1);
  const optionId = (preset: ProviderPreset) => `${ids}-${preset.id}`;
  useEffect(() => {
    const option = shown[current];
    if (!option) return;
    document.getElementById(optionId(option))?.scrollIntoView?.({ block: 'nearest' });
  });
  const custom = presets.find((preset) => preset.connect === 'custom');
  return (
    <>
      <Header title="Add provider" close={close} />
      <input
        ref={searchBox}
        type="search"
        className="add-provider-search"
        aria-label="Search providers"
        placeholder="Search providers…"
        data-autofocus
        spellCheck={false}
        role="combobox"
        aria-expanded="true"
        aria-controls={`${ids}-list`}
        aria-activedescendant={shown[current] ? optionId(shown[current]) : undefined}
        value={query}
        onChange={(event) => {
          setQuery(event.target.value);
          setActive(0);
        }}
        onKeyDown={(event) => {
          if (imeKey(event.nativeEvent)) return;
          const move = (to: number) => {
            event.preventDefault();
            setActive(Math.max(0, Math.min(shown.length - 1, to)));
          };
          if (event.key === 'ArrowDown') move(current + 1);
          else if (event.key === 'ArrowUp') move(current - 1);
          else if (event.key === 'Home' && !query) move(0);
          else if (event.key === 'End' && !query) move(shown.length - 1);
          else if (event.key === 'Enter' && shown[current]) {
            event.preventDefault();
            choose(shown[current]);
          }
        }}
      />
      {note && (
        <p className="muted add-provider-note" role="status">
          {note}
        </p>
      )}
      <div className="add-provider-list" id={`${ids}-list`} role="listbox" ref={list}>
        {shownSections.map((section) => (
          <div
            key={section.title}
            role="group"
            aria-labelledby={section.title ? `${ids}-${section.title}` : undefined}
            aria-label={section.title ? undefined : 'Matching providers'}
          >
            {section.title && (
              <h3 id={`${ids}-${section.title}`} className="add-provider-section">
                {section.title}
              </h3>
            )}
            {section.presets.map((preset) => {
              const index = shown.indexOf(preset);
              return (
                <div
                  key={preset.id}
                  id={optionId(preset)}
                  role="option"
                  aria-selected={index === current}
                  className="add-provider-option"
                  onMouseMove={() => {
                    if (index !== current) setActive(index);
                  }}
                  onClick={() => choose(preset)}
                >
                  <ProviderIcon preset={preset} name={preset.name} />
                  <span className="add-provider-option-text">
                    <span className="add-provider-option-name">
                      {pickerName(preset)}
                      {preset.experimental && <span className="settings-badge">Experimental</span>}
                      {added(preset, providers) && <span className="settings-badge">Added</span>}
                    </span>
                    <span className="muted">{preset.description}</span>
                  </span>
                </div>
              );
            })}
          </div>
        ))}
        {shown.length === 0 && (
          <div className="add-provider-empty" role="status">
            <p>No provider matches “{query.trim()}”.</p>
            {custom && (
              <button type="button" onClick={() => choose(custom)}>
                Connect any OpenAI-compatible server
              </button>
            )}
          </div>
        )}
      </div>
    </>
  );
}

type StepProps = AddProviderProps & {
  preset: ProviderPreset;
  back(note?: string): void;
  register(handlers: StepHandlers): void;
  /** Closes the sheet as the step under way says: its Close and a click around it. */
  dismiss(): void;
};

/** What a successful add shows until Done: the provider and its models. */
function Connected({
  preset,
  name,
  detail,
  done,
}: {
  preset: ProviderPreset;
  name: string;
  detail: string;
  done(): void;
}) {
  return (
    <div className="add-provider-done" role="status">
      <ProviderIcon preset={preset} name={name} />
      <div>
        <strong>{name} is connected</strong>
        <p className="muted">{detail}</p>
      </div>
      <button type="button" className="primary" autoFocus onClick={done}>
        Done
      </button>
    </div>
  );
}

/** A key preset, a local server or a custom one: what it needs, checked, then saved. */
function ConnectStep({
  preset,
  providers,
  canCheck,
  add,
  show,
  close,
  back,
  register,
  dismiss,
  fail,
}: StepProps) {
  const custom = preset.connect === 'custom';
  const local = preset.connect === 'local';
  const keyed = preset.connect === 'key';
  const single = preset.providers.length === 1;
  const template = preset.providers[0];
  const env = presetEnv(preset);
  const [key, setKey] = useState('');
  const [useEnv, setUseEnv] = useState(false);
  const [variable, setVariable] = useState('');
  const [name, setName] = useState('');
  const [baseUrl, setBaseUrl] = useState('');
  const [api, setApi] = useState<ProviderApi>(template?.api ?? 'chat');
  const [phase, setPhase] = useState<'idle' | 'checking' | 'saving'>('idle');
  const [error, setError] = useState<{
    message: string;
    detail?: string;
    /** The check failed, which a custom server may be saved past. */
    checked?: boolean;
  } | null>(null);
  const [done, setDone] = useState<{ id: string; name: string; detail: string } | null>(null);
  const attempt = useRef(0);
  const keyField = useRef<HTMLInputElement>(null);
  const urlField = useRef<HTMLInputElement>(null);
  useStep(register, {
    escape: () => {
      if (done) show(done.id, 'added');
      else if (phase === 'checking') {
        // Stops waiting for the check; what it answers later is dropped.
        attempt.current++;
        setPhase('idle');
      } else if (phase === 'idle') back();
    },
    dismiss: () => {
      if (done) return show(done.id, 'added');
      // A check under way saves nothing once the sheet has closed.
      attempt.current++;
      close();
    },
  });
  useEffect(
    () => () => {
      // Gone, by Back or however the sheet closed: no check it began saves.
      attempt.current++;
    },
    [],
  );
  const address = custom || local ? baseUrl.trim() || (custom ? '' : template.baseUrl) : '';
  const choice: PresetChoice = {
    key: keyed && useEnv ? undefined : key,
    env: keyed && useEnv ? variable.trim() || env : undefined,
    baseUrl: baseUrl.trim() || undefined,
    name: name.trim() || (custom ? serverName(baseUrl) : undefined),
    api: custom ? api : undefined,
  };
  const next = fromPreset(preset, providers, choice);
  const defaultName = fromPreset(preset, providers, {
    ...choice,
    name: custom ? serverName(baseUrl) : undefined,
  })[0]?.name;
  // One server is one provider: a local or custom one set up already is named, not added again.
  const twin =
    (custom || local) && address
      ? providers.find((provider) => sameServer(provider.baseUrl, address))
      : keyed && useEnv
        ? providers.find(
            (provider) =>
              provider.preset === preset.id &&
              provider.credential === next[0]?.credential &&
              sameServer(provider.baseUrl, next[0].baseUrl),
          )
        : undefined;
  const invalidUrl = !!baseUrl.trim() && !isHttpUrl(baseUrl);
  const ready =
    !twin &&
    !invalidUrl &&
    (keyed ? (useEnv ? !!(variable.trim() || env) : !!key.trim()) : custom ? !!address : true);
  const busy = phase !== 'idle';
  const save = async (checked: number | null, unchecked = false) => {
    setPhase('saving');
    const saved = await add(next);
    if (!saved) {
      setPhase('idle');
      setError({ message: 'Couldn’t save the provider. Try again.' });
      return;
    }
    // How it connects, never which provider.
    track({ event: 'provider_added', kind: preset.connect });
    setDone({
      id: next[0].id,
      name: next[0].name || next[0].id,
      detail:
        checked !== null
          ? `${modelCount(checked)} in the model picker.`
          : unchecked
            ? 'Added without checking it. Its models show in the model picker if it answers.'
            : 'Its models show in the model picker once River Pilot has listed them.',
    });
  };
  const connect = async (event?: FormEvent) => {
    event?.preventDefault();
    if (!ready || busy) return;
    setError(null);
    if (!canCheck) return save(null);
    const id = ++attempt.current;
    setPhase('checking');
    let results;
    try {
      results = await Promise.all(next.map((provider) => checkProvider(provider)));
    } catch (failure) {
      // The host could not check it: nothing is saved unchecked but by asking.
      if (attempt.current !== id) return;
      fail(failure);
      setPhase('idle');
      setError({ message: 'River Pilot couldn’t check this provider. Try again.', checked: true });
      return;
    }
    if (attempt.current !== id) return;
    const failed = results.find((result) => result.error !== undefined);
    if (failed?.error !== undefined) {
      setPhase('idle');
      setError({
        message: problemText(failed.error, {
          name: next[0].name || preset.name,
          baseUrl: next[0].baseUrl,
          local,
        }),
        detail: failed.error,
        checked: true,
      });
      const problem = problemOf(failed.error);
      requestAnimationFrame(() =>
        (problem === 'url' || problem === 'network' ? urlField : keyField).current?.focus(),
      );
      return;
    }
    return save(results.reduce((sum, result) => sum + (result.models?.length ?? 0), 0));
  };
  if (done)
    return (
      <>
        <Header title={`Add ${pickerName(preset)}`} close={dismiss} />
        <Connected
          preset={preset}
          name={done.name}
          detail={done.detail}
          done={() => show(done.id, 'added')}
        />
      </>
    );
  const keyUrl = safeWebUrl(preset.keyUrl);
  return (
    <form className="add-provider-form" onSubmit={(event) => void connect(event)} noValidate>
      <Header
        title={`Add ${pickerName(preset)}`}
        preset={preset}
        back={() => back()}
        busy={busy}
        close={dismiss}
      />
      <p className="muted">{preset.description}</p>
      <PresetNotice preset={preset} fail={fail} />
      {custom && (
        <label>
          <span>Base URL</span>
          <input
            ref={urlField}
            aria-label="Provider base URL"
            placeholder="https://example.com/v1"
            value={baseUrl}
            autoFocus
            spellCheck={false}
            disabled={busy}
            aria-invalid={invalidUrl || undefined}
            onChange={(event) => setBaseUrl(event.target.value)}
          />
        </label>
      )}
      {keyed && !useEnv && (
        <label>
          <span>API key</span>
          <input
            ref={keyField}
            aria-label="API key"
            type="password"
            autoComplete="off"
            placeholder="Paste your key"
            value={key}
            autoFocus
            spellCheck={false}
            disabled={busy}
            onChange={(event) => setKey(event.target.value)}
          />
        </label>
      )}
      {keyed && useEnv && (
        <p className="muted">
          Reads the key from <code>{variable.trim() || env}</code> in the environment River Pilot
          started from.
        </p>
      )}
      {custom && (
        <label>
          <span>API key</span>
          <input
            ref={keyField}
            aria-label="API key"
            type="password"
            autoComplete="off"
            placeholder="None, if the server needs none"
            value={key}
            spellCheck={false}
            disabled={busy}
            onChange={(event) => setKey(event.target.value)}
          />
        </label>
      )}
      {local && (
        <p className="muted">
          River Pilot connects to {preset.name} at <code>{address}</code>.
        </p>
      )}
      {invalidUrl && (
        <p className="add-provider-error" role="alert">
          A base URL starts with http:// or https://.
        </p>
      )}
      {twin && (
        <p className="add-provider-error" role="alert">
          {hostOf(twin.baseUrl)} is set up already, as {twin.name || twin.id}.
        </p>
      )}
      {error &&
        (error.detail ? (
          <ErrorDetails message={error.message} detail={error.detail} />
        ) : (
          <p className="add-provider-error" role="alert">
            {error.message}
          </p>
        ))}
      {keyUrl && (
        <a
          className="add-provider-link"
          href={keyUrl}
          rel="noopener noreferrer"
          title={keyUrl}
          onClick={(event) => {
            event.preventDefault();
            void openWebUrl(keyUrl).catch(fail);
          }}
        >
          Where do I get a key?
        </a>
      )}
      <details className="settings-more">
        <summary>Advanced</summary>
        <div className="add-provider-advanced">
          {single && (
            <label>
              <span>Name</span>
              <input
                aria-label="Provider name"
                placeholder={defaultName}
                value={name}
                disabled={busy}
                onChange={(event) => setName(event.target.value)}
              />
            </label>
          )}
          {keyed && env && (
            <label className="check">
              <input
                type="checkbox"
                checked={useEnv}
                disabled={busy}
                onChange={(event) => setUseEnv(event.target.checked)}
              />
              <span>Read the key from an environment variable</span>
            </label>
          )}
          {keyed && useEnv && (
            <label>
              <span>Environment variable</span>
              <input
                aria-label="Key environment variable"
                placeholder={env}
                value={variable}
                spellCheck={false}
                disabled={busy}
                onChange={(event) => setVariable(event.target.value)}
              />
            </label>
          )}
          {!custom && single && (
            <label>
              <span>Base URL</span>
              <input
                ref={urlField}
                aria-label="Provider base URL"
                placeholder={template.baseUrl}
                value={baseUrl}
                spellCheck={false}
                disabled={busy}
                aria-invalid={invalidUrl || undefined}
                onChange={(event) => setBaseUrl(event.target.value)}
              />
            </label>
          )}
          {custom && (
            <label>
              <span>API</span>
              <select
                aria-label="Provider API"
                value={api}
                disabled={busy}
                onChange={(event) => setApi(event.target.value as ProviderApi)}
              >
                {(['chat', 'responses'] as const).map((each) => (
                  <option key={each} value={each}>
                    {API_LABELS[each]}
                  </option>
                ))}
              </select>
            </label>
          )}
        </div>
      </details>
      <footer className="add-provider-foot">
        {phase === 'checking' && (
          <span className="add-provider-checking" role="status">
            <span className="add-provider-spinner" aria-hidden="true" />
            Checking {hostOf(next[0]?.baseUrl ?? '')}…
          </span>
        )}
        {custom && error?.checked && (
          <button type="button" disabled={busy} onClick={() => void save(null, true)}>
            Save anyway
          </button>
        )}
        {/* A local server needs nothing typed: Connect has the focus. */}
        <button type="submit" className="primary" autoFocus={local} disabled={!ready || busy}>
          {phase === 'checking' ? 'Checking…' : phase === 'saving' ? 'Saving…' : 'Connect'}
        </button>
      </footer>
    </form>
  );
}

/**
 * A sign-in preset: its account and providers are saved, the browser opens
 * on its sign-in, and the sheet waits for it. Canceling, or a sign-in that
 * fails, takes back what was saved.
 */
function SignInStep(props: StepProps) {
  const { preset, providers, signIns, add, remove, back, close, register, dismiss, fail } = props;
  // Fixed when the step opens: what adding would add.
  const [plan] = useState(() => {
    const account = presetAccount(preset, providers);
    const next = fromPreset(
      preset,
      providers,
      { account },
      accountLabels(preset, account, signIns),
    );
    const signIn = account ? presetSignIn(preset, account, next[0]?.name || account) : undefined;
    return { account: account ?? preset.signIn ?? '', next, signIn };
  });
  const another = plan.account !== preset.signIn;
  const [phase, setPhase] = useState<'confirm' | 'saving' | 'signing' | 'failed'>(
    another ? 'confirm' : 'saving',
  );
  const started = useRef(false);
  // The sheet closed while the account was being saved: what was saved goes again.
  const abandoned = useRef(false);
  const name = plan.next[0]?.name || preset.name;
  /** Takes back what this step added; true once the host has the list without it. */
  const undo = async () => {
    const removed = await remove(plan.next.map(({ id }) => id));
    if (!removed) fail(new Error(`Could not take back the ${preset.name} providers just added`));
    return removed;
  };
  const start = async () => {
    setPhase('saving');
    const saved = await add(
      plan.next,
      plan.signIn ? { account: plan.account, config: plan.signIn } : undefined,
    );
    if (abandoned.current) {
      if (saved) await undo();
      return;
    }
    setPhase(saved ? 'signing' : 'failed');
  };
  useEffect(() => {
    if (another || started.current) return;
    started.current = true;
    void start();
    // Once, as the step opens.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useStep(register, {
    escape: () => {
      if (phase === 'confirm' || phase === 'failed') back();
    },
    dismiss: () => {
      if (phase === 'saving') abandoned.current = true;
      close();
    },
  });
  // However the step goes (Settings closing too), an account still being
  // saved is taken back once saved.
  const saving = useRef(false);
  useEffect(() => {
    saving.current = phase === 'saving';
  });
  useUnmount(() => {
    if (saving.current) abandoned.current = true;
  });
  const header = (
    <Header
      title={another ? `Add another ${preset.name} account` : `Add ${preset.name}`}
      preset={preset}
      back={() => back()}
      busy={phase === 'saving' || phase === 'signing'}
      close={dismiss}
    />
  );
  if (phase === 'confirm')
    return (
      <>
        {header}
        <p className="muted">{preset.description}</p>
        <p>
          You have a {preset.name} account here already. This adds another beside it, named {name}.
        </p>
        <PresetNotice preset={preset} fail={fail} />
        <footer className="add-provider-foot">
          <button type="button" className="primary" autoFocus onClick={() => void start()}>
            Sign in to another account
          </button>
        </footer>
      </>
    );
  if (phase === 'saving' || phase === 'failed')
    return (
      <>
        {header}
        <p className="muted">{preset.description}</p>
        {phase === 'failed' ? (
          <p className="add-provider-error" role="alert">
            Couldn’t add {preset.name}. Try again.
          </p>
        ) : (
          <p className="add-provider-checking" role="status">
            <span className="add-provider-spinner" aria-hidden="true" />
            Setting up {preset.name}…
          </p>
        )}
        {phase === 'failed' && (
          <footer className="add-provider-foot">
            <button type="button" className="primary" autoFocus onClick={() => void start()}>
              Try again
            </button>
          </footer>
        )}
      </>
    );
  const step = {
    ...props,
    header,
    name,
    lead: plan.next[0]?.id ?? '',
    group: plan.next,
    finish: async (canceled: boolean, leaving: boolean) => {
      const removed = await undo();
      if (leaving) return;
      back(
        !removed
          ? `Couldn’t take back ${name}. Remove it from the list.`
          : canceled
            ? 'Sign-in canceled. Nothing was added.'
            : `Couldn’t cancel the ${preset.name} sign-in. Nothing was added.`,
      );
    },
  };
  return plan.account === 'chatgpt' ? (
    <SignInProgress {...step} account={props.chatgpt} label="ChatGPT" />
  ) : (
    <OAuthProgress {...step} accountName={plan.account} label={plan.signIn?.name || name} />
  );
}

type ProgressProps = StepProps & {
  header: ReactNode;
  name: string;
  lead: string;
  group: ProviderConfig[];
  /** Takes back what the step added, once its sign-in is canceled (or could not be). */
  finish(canceled: boolean, leaving: boolean): Promise<void>;
};

function OAuthProgress({
  accountName,
  ...props
}: ProgressProps & { accountName: string; label: string }) {
  return <SignInProgress {...props} account={useSignIn(accountName)} />;
}

/** Waits for a sign-in the step began, and says when its models are in. */
function SignInProgress({
  preset,
  account,
  label,
  header,
  name,
  lead,
  group,
  models,
  loading,
  show,
  close,
  register,
  finish,
  fail,
}: ProgressProps & { account: ChatgptAccount; label: string }) {
  const { status, phase, error, act, perform } = account;
  const begun = useRef(false);
  // The account operations this step started that have not settled: the
  // browser sign-in, a code sign-in, a code being checked. An account
  // refuses a cancel while one runs, so giving up waits for them.
  const running = useRef(new Set<Promise<unknown>>());
  // Whether this step started a sign-in at all, which giving up cancels.
  const started = useRef(false);
  const [opened, setOpened] = useState(false);
  const [canceling, setCanceling] = useState(false);
  const givingUp = useRef(false);
  const [code, setCode] = useState('');
  const [codePage, setCodePage] = useState('');
  /** Runs an account operation this step owns; none once it has given up. */
  const own = <T,>(operation: () => Promise<T>): Promise<T | undefined> => {
    if (givingUp.current) return Promise.resolve(undefined);
    started.current = true;
    const run = operation();
    running.current.add(run);
    void run.finally(() => running.current.delete(run));
    return run;
  };
  const begin = () => {
    void own(() => act('begin')).finally(() => setOpened(true));
  };
  const finishSignOut = () => {
    void own(async () => {
      if (!(await act('sign_out'))) return false;
      if (givingUp.current) return false;
      return act('begin');
    }).finally(() => setOpened(true));
  };
  const beginCode = () =>
    void own(() => perform?.('code_begin') ?? Promise.resolve(undefined)).then((page) => {
      // Given up meanwhile, the page stays shut.
      if (givingUp.current || typeof page !== 'string') return;
      setCodePage(page);
      // The page may be opened on another device: one that does not open here is no error.
      void openWebUrl(page).catch(() => {});
    });
  const finishCode = () =>
    void own(() => perform?.('code_finish', code.trim()) ?? Promise.resolve(undefined));
  // The browser opens once the account's state is known, unless it is signed in already.
  useEffect(() => {
    if (!status || begun.current || givingUp.current) return;
    begun.current = true;
    if (!status.signedIn || status.requiresReauth) begin();
    // `begin` is this render's; the effect runs once the status is known.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [status]);
  const signedIn = !canceling && !!status?.signedIn && status.ready;
  // Signed in, the step is done: going away then takes nothing back.
  const connected = useRef(false);
  useEffect(() => {
    connected.current = signedIn;
  });
  const awaitingCode = !!(status?.pending && status.awaitingCode);
  /**
   * Cancels the sign-in this step began, once its start has settled (an
   * account refuses a cancel while it starts one), then takes back what the
   * step added. `leaving`: the sheet has closed, and says nothing more.
   */
  const giveUp = async (leaving: boolean) => {
    if (givingUp.current) return;
    givingUp.current = true;
    if (!leaving) setCanceling(true);
    // Every operation it started settles first, however it ends.
    while (running.current.size > 0) await Promise.allSettled([...running.current]);
    let canceled = true;
    if (started.current) {
      canceled = await act('cancel');
      if (!canceled) fail(new Error(`Could not cancel the ${label} sign-in`));
    }
    await finish(canceled, leaving);
  };
  useStep(register, {
    escape: () => {
      if (signedIn) show(lead, 'added');
      else void giveUp(false);
    },
    dismiss: () => {
      if (signedIn) return show(lead, 'added');
      void giveUp(true);
      close();
    },
  });
  // Gone without finishing, by whatever closed it: the sign-in is canceled
  // and what the step added is taken back.
  useUnmount(() => {
    if (!connected.current) void giveUp(true);
  });
  if (signedIn) {
    const count = groupModels(group, models).length;
    const waiting = loading?.some((id) => group.some((provider) => provider.id === id));
    return (
      <>
        {header}
        <Connected
          preset={preset}
          name={name}
          detail={[
            status?.email ? `Signed in as ${status.email}` : 'Signed in',
            count > 0
              ? `${modelCount(count)} in the model picker`
              : waiting || !models
                ? 'Loading models…'
                : 'Its models show in the model picker once listed',
          ].join(' · ')}
          done={() => show(lead, 'added')}
        />
      </>
    );
  }
  if (canceling)
    return (
      <>
        {header}
        <p className="add-provider-checking" role="status">
          <span className="add-provider-spinner" aria-hidden="true" />
          Canceling the sign-in…
        </p>
      </>
    );
  const signingOutFailed =
    !!status && status.signedIn && !status.ready && !status.requiresReauth && !status.pending;
  const failure = !status?.pending && phase === null ? error || status?.error : '';
  // The block has its own words; what else went wrong shows beside them.
  const problem = failure && !error && status?.appealUrl ? status.attemptError : failure;
  return (
    <>
      {header}
      <p className="muted">{preset.description}</p>
      <PresetNotice preset={preset} fail={fail} />
      <p className="add-provider-checking" role="status">
        {(phase === 'sign_out' || (!failure && !signingOutFailed)) && (
          <span className="add-provider-spinner" aria-hidden="true" />
        )}
        {phase === 'sign_out'
          ? 'Finishing previous sign-out…'
          : signingOutFailed
            ? 'Previous sign-out didn’t finish.'
            : failure
              ? 'Sign-in didn’t finish.'
              : !status || !opened || phase === 'begin'
                ? 'Opening your browser…'
                : phase === 'code_begin'
                  ? 'Starting sign-in…'
                  : phase === 'code_finish'
                    ? 'Checking the code…'
                    : awaitingCode
                      ? `Sign in on the ${label} page, then paste the code it shows.`
                      : status.pending
                        ? 'Finish signing in in your browser.'
                        : 'Sign-in didn’t finish.'}
      </p>
      {awaitingCode && (
        <>
          {codePage && (
            <p className="muted">
              Open <code className="selectable">{codePage}</code> on any device.
            </p>
          )}
          <label>
            <span>Code</span>
            <input
              aria-label={`${label} sign-in code`}
              value={code}
              autoFocus
              spellCheck={false}
              autoComplete="off"
              disabled={phase !== null}
              onChange={(event) => setCode(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && code.trim() && !imeKey(event.nativeEvent))
                  finishCode();
              }}
            />
          </label>
        </>
      )}
      {failure && status?.appealUrl && (
        <AccountBlocked label={label} appealUrl={status.appealUrl} />
      )}
      {problem && (
        <ErrorDetails
          message={
            signingOutFailed
              ? `Finish signing out of ${label} before signing in again.`
              : `Couldn’t sign in to ${label}.`
          }
          detail={problem}
        />
      )}
      <footer className="add-provider-foot">
        {status?.codeSignIn && !awaitingCode && !signingOutFailed && perform && (
          <button type="button" className="subtle" disabled={phase !== null} onClick={beginCode}>
            Sign in with a code
          </button>
        )}
        <button type="button" autoFocus onClick={() => void giveUp(false)}>
          Cancel
        </button>
        {awaitingCode ? (
          <button
            type="button"
            className="primary"
            disabled={phase !== null || !code.trim()}
            onClick={finishCode}
          >
            Finish sign-in
          </button>
        ) : signingOutFailed ? (
          <button
            type="button"
            className="primary"
            disabled={phase !== null}
            onClick={() => {
              finishSignOut();
            }}
          >
            Finish sign-out
          </button>
        ) : (
          (failure || (status && opened && !status.pending && phase === null)) && (
            <button type="button" className="primary" onClick={begin}>
              Try again
            </button>
          )
        )}
      </footer>
    </>
  );
}
