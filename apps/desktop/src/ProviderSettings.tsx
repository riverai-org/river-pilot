import { openWebUrl, safeWebUrl } from './openLink';
import {
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { backend } from './api';
import { AddProvider } from './AddProvider';
import {
  AccountControls,
  type ChatgptAccount,
  type ChatgptStatus,
  useChatgptOffered,
  useDesktopVendorSignIns,
  useSignIn,
  vendorOf,
} from './ChatgptControls';
import { ErrorDetails } from './ErrorDetails';
import { isLocal } from './hosts';
import { imeKey } from './keys';
import { modelCount, problemLabel, problemText } from './providerCheck';
import { providerGroups } from './providerGroups';
import { ProviderBillingCard } from './ProviderBillingCard';
import { refreshProviderBilling, useAccountBilling } from './providerBilling';
import { ProviderLimitsCard, ProviderLimitsInline } from './UsageLimits';
import { refreshProviderLimits, useAccountLimits } from './providerLimits';
import { ProviderWalletCard, ProviderWalletInline } from './ProviderWallet';
import { refreshProviderWallets, useAccountWallet } from './providerWallets';
import { markPreset, ProviderIcon } from './ProviderIcon';
import { SettingsGroup, useSettingsSearching } from './settingsSearch';
import type {
  ModelList,
  ProviderApi,
  ProviderConfig,
  ProviderPreset,
  SignInConfig,
  Thread,
} from './types';

export const API_LABELS: Record<ProviderApi, string> = {
  responses: 'Responses',
  messages: 'Messages',
  interactions: 'Interactions',
  chat: 'Chat Completions',
};

/** The presets the host offered last, shown at once while it is asked again. */
let presetCache: ProviderPreset[] | undefined;

/** The presets this host offers. */
export async function loadPresets(
  ask = () => backend<ProviderPreset[]>('provider_presets', {}),
): Promise<ProviderPreset[]> {
  const presets = await ask();
  if (!Array.isArray(presets)) throw new Error('The host sent no provider presets');
  return (presetCache = presets);
}

/** The presets: the last ones at once, then the host's own, which may differ after an attach. */
export function usePresets(fail: (error: unknown) => void) {
  const [presets, setPresets] = useState(presetCache);
  const failed = useEffectEvent((error: unknown) => fail(error));
  useEffect(() => {
    let active = true;
    loadPresets().then(
      (loaded) => {
        if (active) setPresets(loaded);
      },
      (error: unknown) => {
        if (active) failed(error);
      },
    );
    return () => {
      active = false;
    };
  }, []);
  return presets;
}

/** `base` when no provider has it, else the first free `base-2`, `base-3`… */
export function uniqueId(base: string, taken: readonly string[]): string {
  const slug =
    base
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, '-')
      .replace(/^-+|-+$/g, '')
      // Kept under the no-artificial-limits rule (confirmed by the maintainer,
      // 2026-11-24): leaves room for a `-N` suffix within the 64-character id
      // limit.
      .slice(0, 48) || 'provider';
  if (!taken.includes(slug)) return slug;
  for (let n = 2; ; n++) if (!taken.includes(`${slug}-${n}`)) return `${slug}-${n}`;
}

/**
 * The names `preset`'s providers get beside `taken`: their own, or, when
 * one is taken, each with the first number free for all of them (`OpenAI
 * 2`), so a preset added again reads apart from the first.
 */
export function presetNames(names: readonly string[], taken: readonly string[]): string[] {
  for (let n = 1; ; n++) {
    const numbered = names.map((name) => (n === 1 || !name ? name : `${name} ${n}`));
    if (!numbered.some((name) => name && taken.includes(name))) return numbered;
  }
}

/** What the user gave when adding a preset. */
export interface PresetChoice {
  /** A key to store; empty keeps the preset's environment variable. */
  key?: string;
  /** The environment variable to read the key from instead. */
  env?: string;
  /** A local or custom server's base URL. */
  baseUrl?: string;
  /** The provider's name: a custom server's, or one for a one-provider preset. */
  name?: string;
  /** A custom server's wire API. */
  api?: ProviderApi;
  /** The sign-in account its `session:` providers use, in place of the preset's own. */
  account?: string;
}

/** The account a `session:` credential names, if any. */
export function accountOf(provider: ProviderConfig): string {
  return provider.credential.startsWith('session:') ? provider.credential.slice(8) : '';
}

/** The wire APIs a group's providers speak, as one line: `Responses, Messages and Interactions`. */
function apiList(group: readonly ProviderConfig[]): string {
  const labels = [...new Set(group.map((provider) => API_LABELS[provider.api] ?? provider.api))];
  return labels.length > 1
    ? `${labels.slice(0, -1).join(', ')} and ${labels[labels.length - 1]}`
    : labels.join('');
}

/** A suffix no account has had: a random UUID's 32 hex digits. */
function freshSuffix(): string {
  return crypto.randomUUID().replaceAll('-', '');
}

/**
 * The OAuth sign-in account adding `preset` uses: the preset's own while no
 * provider uses it, else a new one (`svc-<32 hex digits>`), so adding a sign-in
 * preset again adds another account beside the first rather than more
 * providers on it. A new account's name is random, not the next number:
 * the host keeps a removed account's tokens until it is signed out of, and
 * a reused name would sign the new account in as the old one. None for a
 * preset with no OAuth sign-in, such as ChatGPT's, which has one account
 * per host.
 */
export function presetAccount(
  preset: ProviderPreset,
  providers: readonly ProviderConfig[],
  fresh: () => string = freshSuffix,
): string | undefined {
  const base = preset.signIn;
  if (!base || !preset.oauth) return undefined;
  if (!providers.some((provider) => accountOf(provider) === base)) return base;
  // Kept under the no-artificial-limits rule (confirmed by the maintainer,
  // 2026-11-24): with `-` and 32 hex digits it fills the 64-character id limit.
  return `${base.slice(0, 31)}-${fresh()}`;
}

/**
 * The names a new account of `preset`'s reads apart from: every configured
 * sign-in's, since its providers and its sign-in take one name. None for
 * the preset's own account, which keeps its name.
 */
export function accountLabels(
  preset: ProviderPreset,
  account: string | undefined,
  signIns: Readonly<Record<string, SignInConfig>>,
): string[] {
  if (!account || account === preset.signIn) return [];
  return Object.entries(signIns).map(([key, signIn]) => signIn.name || key);
}

/**
 * The sign-in `account` gets for `preset`: the preset's own as it is, and
 * another account named as its first provider is (`Svc 2`), so its
 * controls read apart from the first account's.
 */
export function presetSignIn(
  preset: ProviderPreset,
  account: string,
  name: string,
): SignInConfig | undefined {
  if (!preset.oauth) return undefined;
  return account === preset.signIn ? preset.oauth : { ...preset.oauth, name };
}

/** A credential as the user typed it: a reference as given, else a key to store. */
export function credentialFrom(text: string): string {
  const value = text.trim();
  if (value === 'none' || /^(env|file|session):\S/.test(value) || /^token:\S/.test(value))
    return value;
  return `token:${value}`;
}

/** The providers `preset` creates, connected as `choice` says. */
export function fromPreset(
  preset: ProviderPreset,
  existing: readonly ProviderConfig[],
  choice: PresetChoice,
  /** Names to read apart from besides the providers' own, such as other accounts'. */
  otherNames: readonly string[] = [],
): ProviderConfig[] {
  const taken = existing.map((provider) => provider.id);
  const custom = preset.connect === 'custom';
  const named = preset.providers.length === 1 ? (choice.name?.trim() ?? '') : '';
  const names = presetNames(
    preset.providers.map((template) => named || template.name || ''),
    [...existing.map((provider) => provider.name || provider.id), ...otherNames],
  );
  return preset.providers.map((template, index) => {
    const name = names[index];
    const id = uniqueId(custom && named ? named : template.id, taken);
    taken.push(id);
    const provider: ProviderConfig = { ...template, id, name };
    // A base URL given is a custom or local server's, or another address
    // for a one-provider preset's API (a proxy, a region).
    if (
      (custom || preset.connect === 'local' || preset.providers.length === 1) &&
      choice.baseUrl?.trim()
    )
      provider.baseUrl = choice.baseUrl.trim();
    if (custom && choice.api) provider.api = choice.api;
    if (choice.key?.trim()) provider.credential = credentialFrom(choice.key);
    else if (choice.env?.trim()) provider.credential = `env:${choice.env.trim()}`;
    else if (choice.account && preset.signIn && accountOf(provider) === preset.signIn)
      provider.credential = `session:${choice.account}`;
    return provider;
  });
}

/** A preset's name, marked when it is an experiment. */
export function presetLabel(preset: ProviderPreset): string {
  return preset.experimental ? `${preset.name} (experimental)` : preset.name;
}

/** What a preset says to know before using it, with its link. */
export function PresetNotice({
  preset,
  fail,
}: {
  preset: ProviderPreset;
  fail(error: unknown): void;
}) {
  if (!preset.notice && !preset.experimental) return null;
  const url = safeWebUrl(preset.noticeUrl);
  return (
    <p className="muted" data-notice={preset.id}>
      {preset.experimental && <strong>Experimental. </strong>}
      {preset.notice}
      {url && (
        <>
          {' '}
          <a
            href={url}
            rel="noopener noreferrer"
            title={url}
            onClick={(event) => {
              event.preventDefault();
              void openWebUrl(url).catch(fail);
            }}
          >
            {preset.noticeUrl!.replace(/^https:\/\//, '')}
          </a>
        </>
      )}
    </p>
  );
}

/** The environment variable a key preset reads its key from by default. */
export function presetEnv(preset: ProviderPreset): string {
  const credential = preset.providers[0]?.credential ?? '';
  return credential.startsWith('env:') ? credential.slice(4) : '';
}

/** The threads on this host whose model one of `ids`' providers serves, by its reference. */
export function threadsUsing(ids: readonly string[], threads: readonly Thread[]): Thread[] {
  return threads.filter(
    (thread) =>
      !thread.deleted &&
      thread.placement !== 'retired' &&
      isLocal(thread) &&
      ids.some((id) => thread.model.startsWith(`${id}/`)),
  );
}

/** How a provider stands, as its row says it in a few words. */
export interface RowStatus {
  text: string;
  tone: 'ok' | 'warn' | 'error' | 'quiet';
  /** The error its listing failed with, shown in full in its details. */
  error?: string;
}

/** The models the model list holds from `group`'s providers. */
export function groupModels(group: readonly ProviderConfig[], list: ModelList | undefined) {
  const ids = new Set(group.map((provider) => provider.id));
  return (list?.models ?? []).filter((model) =>
    model.group ? model.group === group[0].id : ids.has(model.endpoint ?? model.provider ?? ''),
  );
}

/**
 * What a provider's row says of it: from the model list, its models or why
 * it lists none; for a sign-in's providers, the account's state first.
 */
export function rowStatus(
  group: readonly ProviderConfig[],
  catalog: Pick<ProviderCatalog, 'list' | 'refreshing' | 'loading'>,
  account?: { status: ChatgptStatus | null; phase: string | null },
  /** A server on this machine, which is not running rather than out of reach. */
  local = false,
): RowStatus {
  const ids = new Set(group.map((provider) => provider.id));
  if (account) {
    const { status, phase } = account;
    if (!status) return { text: 'Checking account…', tone: 'quiet' };
    if (status.unavailable) return { text: 'Can’t sign in from this host', tone: 'warn' };
    if (status.pending || phase === 'begin') return { text: 'Signing in…', tone: 'quiet' };
    if (!status.signedIn) return { text: 'Not signed in', tone: 'warn' };
    if (status.requiresReauth) return { text: 'Sign in again', tone: 'warn' };
    if (!status.ready) return { text: 'Account not ready', tone: 'warn' };
  }
  const error = catalog.list?.errors.find((entry) => ids.has(entry.endpoint))?.error;
  const who = account?.status?.email ? `${account.status.email} · ` : account ? 'Signed in · ' : '';
  if (error) return { text: `${who}${problemLabel(error, local)}`, tone: 'error', error };
  const unavailable = catalog.list?.unavailable?.find((entry) => ids.has(entry.provider));
  if (unavailable && !account)
    return {
      text: problemLabel(unavailable.reason, local),
      tone: 'warn',
      error: unavailable.reason,
    };
  const count = groupModels(group, catalog.list).length;
  if (catalog.loading?.some((id) => ids.has(id)) || (!catalog.list && catalog.refreshing))
    return { text: `${who}Loading models…`, tone: 'quiet' };
  if (!catalog.list) return { text: account ? 'Signed in' : '', tone: 'quiet' };
  if (count === 0) return { text: `${who}No models listed`, tone: 'warn' };
  return { text: `${account ? who : 'Connected · '}${modelCount(count)}`, tone: 'ok' };
}

/**
 * The presets that can be added from this desktop, of those its host offers; none while
 * either is being asked. Settings' "Add provider" and the setup wizard's both list these.
 */
export function useAddable(presets: ProviderPreset[] | undefined) {
  const chatgptOffered = useChatgptOffered(presets);
  const desktop = useDesktopVendorSignIns();
  // The vendor sign-in `signIn` is, when this desktop's build leaves it out
  // (a host of another build may still offer it); `null` for any other
  // sign-in, `undefined` while the desktop is asked.
  const leftOut = (signIn: SignInConfig | undefined) => {
    const vendor = vendorOf(signIn);
    if (!vendor) return null;
    if (!desktop) return undefined;
    return desktop.includes(vendor.id) ? null : vendor;
  };
  // A vendor's sign-in preset is added only where this desktop and its host
  // both have its sign-in.
  const addable = presets?.filter(
    (preset) =>
      (preset.signIn !== 'chatgpt' || chatgptOffered === true) && leftOut(preset.oauth) === null,
  );
  return { addable, leftOut, chatgptOffered };
}

/** The model list Settings shows, as `useModelCatalog` keeps it. */
export interface ProviderCatalog {
  list?: ModelList;
  refreshing: boolean;
  error: string;
  loading?: readonly string[];
  refetch(): Promise<void>;
}

/**
 * The provider list: one row a provider, which says how it stands and
 * opens on its settings, and "Add provider", which adds one after checking
 * it. The providers one sign-in adds show as one, their first provider's,
 * and move and go together (`providerGroups`). `providers` holds unsaved
 * edits over `saved`; a field stages its edit as it is typed and saves it
 * on blur, as Settings' other fields do.
 */
export function ProviderSettings({
  providers,
  saved,
  stage,
  save,
  signIns,
  saveSignIn,
  autoOverflowToWallet,
  saveAutoOverflowToWallet,
  chatgpt,
  catalog,
  threads,
  canCheck,
  saving,
  fail,
}: {
  providers: ProviderConfig[];
  saved: ProviderConfig[];
  stage(providers: ProviderConfig[]): void;
  /** Saves the provider list; true once the host has it. */
  save(providers: ProviderConfig[]): Promise<boolean>;
  /** The configured OAuth sign-ins, by account. */
  signIns: Record<string, SignInConfig>;
  /** Saves the sign-in a preset adds, before its providers; true once the host has it. */
  saveSignIn(account: string, signIn: SignInConfig): Promise<boolean>;
  /** Opt-in auto-overflow from a free provider to wallet credits (`provider-overflow.toml`). */
  autoOverflowToWallet?: boolean;
  /** Saves `autoOverflowToWallet`; true once the host has it. */
  saveAutoOverflowToWallet?(enabled: boolean): Promise<boolean>;
  chatgpt: ChatgptAccount;
  catalog: ProviderCatalog;
  /** The threads there are, to say which use a provider about to go. */
  threads: readonly Thread[];
  /** Whether the host checks a provider before it is added (`check_provider`). */
  canCheck: boolean;
  saving: boolean;
  fail(error: unknown): void;
}) {
  const presets = usePresets(fail);
  const { addable, leftOut, chatgptOffered } = useAddable(presets);
  useEffect(() => {
    void refreshProviderBilling();
    void refreshProviderLimits();
    void refreshProviderWallets();
  }, []);
  const [adding, setAdding] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const list = useRef<HTMLDivElement>(null);
  // The list as it stands now, for work the sheet finishes after the render
  // that started it, such as taking back a sign-in canceled as it closed.
  const latest = useRef(providers);
  useLayoutEffect(() => {
    latest.current = providers;
  });
  const changed = (index: number, change: Partial<ProviderConfig>) =>
    providers.map((provider, at) => (at === index ? { ...provider, ...change } : provider));
  const keyBacked = (account: string | undefined) => !!account?.match(/^key-[0-9a-f]{8}-/);
  const update = (index: number, change: Partial<ProviderConfig>) =>
    void save(changed(index, change));
  const savedOf = (id: string) => saved.find((provider) => provider.id === id);
  // Sets up a missing sign-in for `provider`'s account from its preset.
  const repair = (preset: ProviderPreset, provider: ProviderConfig) => {
    const account = accountOf(provider);
    const signIn = presetSignIn(preset, account, provider.name || account);
    return signIn && (() => void saveSignIn(account, signIn));
  };
  const groups = providerGroups(providers);
  // A group moves past the next whole group, its providers together.
  const move = (at: number, by: number) => {
    const next = [...groups];
    const [moved] = next.splice(at, 1);
    next.splice(at + by, 0, moved);
    void save(next.flat());
  };
  /** Opens the row of the provider `id` leads, and brings it into view. */
  const show = (id: string) => {
    setOpen(id);
    requestAnimationFrame(() => {
      const row = list.current?.querySelector<HTMLElement>(`[data-provider="${id}"]`);
      row?.scrollIntoView({ block: 'nearest' });
      row?.querySelector<HTMLElement>('.provider-summary')?.focus();
    });
  };
  const add = (
    <button
      type="button"
      className="primary"
      data-search="providers.add"
      disabled={saving || !addable}
      onClick={() => setAdding(true)}
    >
      Add provider
    </button>
  );
  return (
    <>
      <SettingsGroup title="Providers">
        <div className="settings-row provider-intro">
          <p className="muted">Where your models come from. Each provider adds its own.</p>
          {groups.length > 0 && add}
        </div>
        {groups.length === 0 ? (
          <div className="provider-empty">
            <p role="status">No providers yet. Add one to choose models for your threads.</p>
            {add}
          </div>
        ) : (
          <div className="provider-list" ref={list}>
            {groups.map((group, at) => {
              const [provider] = group;
              const index = providers.indexOf(provider);
              const preset = presets?.find((entry) => entry.id === provider.preset);
              const account = provider.credential.startsWith('session:')
                ? provider.credential.slice('session:'.length)
                : undefined;
              const row = {
                group,
                preset,
                mark: markPreset(provider, presets),
                open: open === provider.id,
                toggle: () => setOpen((current) => (current === provider.id ? null : provider.id)),
                catalog,
                using: threadsUsing(
                  group.map(({ id }) => id),
                  threads,
                ).length,
                saving,
                first: at === 0,
                last: at === groups.length - 1,
                move: (by: number) => move(at, by),
                remove: () => {
                  if (open === provider.id) setOpen(null);
                  void save(providers.filter((other) => !group.includes(other)));
                },
                fail,
                details: (
                  <>
                    <label data-search={`providers.${provider.id}.name`}>
                      <span>Name</span>
                      <Field
                        label={`${provider.id} name`}
                        saved={savedOf(provider.id)?.name}
                        value={provider.name ?? ''}
                        placeholder={provider.id}
                        allowEmpty
                        disabled={saving}
                        edit={(name) => stage(changed(index, { name }))}
                        commit={(name) => update(index, { name })}
                      />
                    </label>
                    {(!account || keyBacked(account)) && (
                      <label data-search={`providers.${provider.id}.credential`}>
                        <span>Key</span>
                        <CredentialField
                          provider={provider}
                          saved={savedOf(provider.id)?.credential}
                          disabled={saving}
                          edit={(credential) =>
                            stage(changed(index, { credential, tokenId: undefined }))
                          }
                          commit={(credential) => update(index, { credential, tokenId: undefined })}
                        />
                      </label>
                    )}
                  </>
                ),
                advanced: group.length === 1 && (
                  // A group's providers each have their own base URL, set by its
                  // preset, which one field could not tell apart.
                  <label data-search={`providers.${provider.id}.baseUrl`}>
                    <span>Base URL</span>
                    <Field
                      label={`${provider.id} base URL`}
                      saved={savedOf(provider.id)?.baseUrl}
                      value={provider.baseUrl}
                      disabled={saving}
                      edit={(baseUrl) => stage(changed(index, { baseUrl }))}
                      commit={(baseUrl) => update(index, { baseUrl })}
                    />
                  </label>
                ),
              };
              if (!account || keyBacked(account)) return <ProviderRow key={provider.id} {...row} />;
              const signIn = signIns[account] ?? preset?.oauth;
              const out = account === 'chatgpt' ? null : leftOut(signIn);
              const missing =
                account === 'chatgpt'
                  ? chatgptOffered === false
                    ? 'This build of River Pilot has no ChatGPT sign-in. Remove this provider.'
                    : undefined
                  : out
                    ? `This build of River Pilot has no ${out.name} sign-in. Remove this provider.`
                    : !signIns[account]
                      ? `No sign-in named ${account} is set up.`
                      : undefined;
              const disabled =
                !!missing || out === undefined || (account === 'chatgpt' && !chatgptOffered);
              const fix =
                !missing || !preset || saving || leftOut(preset.oauth) !== null || out
                  ? undefined
                  : repair(preset, provider);
              const unavailable = disabled
                ? {
                    status: missing
                      ? ({
                          text:
                            out || account === 'chatgpt'
                              ? 'This build of River Pilot can’t sign in to it'
                              : 'Sign-in not set up',
                          tone: 'warn',
                        } satisfies RowStatus)
                      : undefined,
                    notice: missing && (
                      <div className="row">
                        <p className="muted" role="status">
                          {missing}
                          {!fix &&
                            !out &&
                            account !== 'chatgpt' &&
                            ' Remove this provider and add it again.'}
                        </p>
                        {fix && (
                          <button
                            type="button"
                            onClick={() => {
                              fix();
                            }}
                          >
                            Set up sign-in
                          </button>
                        )}
                      </div>
                    ),
                  }
                : undefined;
              const label = account === 'chatgpt' ? 'ChatGPT' : signIns[account]?.name || account;
              // Every provider of one account signs in together: a group is one account.
              // Keep the same row component while presets and desktop sign-ins resolve so
              // ProviderRow updates in place instead of unmounting and dropping focus.
              return account === 'chatgpt' ? (
                <AccountRow
                  key={provider.id}
                  {...row}
                  account={chatgpt}
                  accountId="chatgpt"
                  label={label}
                  connectLabel="Sign in with ChatGPT"
                  unavailable={unavailable}
                />
              ) : (
                <OAuthRow
                  key={provider.id}
                  {...row}
                  account={account}
                  label={label}
                  unavailable={unavailable}
                  autoOverflowToWallet={autoOverflowToWallet}
                  saveAutoOverflowToWallet={saveAutoOverflowToWallet}
                />
              );
            })}
          </div>
        )}
        {catalog.error && <p role="alert">{catalog.error}</p>}
        <details className="settings-more">
          <summary>How providers work</summary>
          <p className="muted">
            A model is a provider and a model it serves, shown as <code>provider/model</code>. A
            model named without its provider runs on the first provider in this list that lists it,
            so order matters: move a provider up in its settings. You can add more than one of a
            kind, each under its own name. A key can be stored here, read from an environment
            variable (<code>env:VAR</code>) or from a file (<code>file:PATH</code>); a stored key is
            never shown again.
          </p>
        </details>
      </SettingsGroup>
      {adding && addable && (
        <AddProvider
          presets={addable}
          providers={providers}
          signIns={signIns}
          chatgpt={chatgpt}
          canCheck={canCheck}
          models={catalog.list}
          loading={catalog.loading}
          add={async (added, signIn) => {
            if (signIn && !(await saveSignIn(signIn.account, signIn.config))) return false;
            return save([...latest.current, ...added]);
          }}
          remove={(ids) => save(latest.current.filter((provider) => !ids.includes(provider.id)))}
          show={(id) => {
            setAdding(false);
            show(id);
          }}
          close={() => setAdding(false)}
          fail={fail}
        />
      )}
    </>
  );
}

interface RowProps {
  group: ProviderConfig[];
  preset: ProviderPreset | undefined;
  /** The preset whose mark it shows (`markPreset`). */
  mark: ProviderPreset | undefined;
  open: boolean;
  toggle(): void;
  catalog: ProviderCatalog;
  /** How many threads use it, which removing it leaves without a model. */
  using: number;
  saving: boolean;
  first: boolean;
  last: boolean;
  move(by: number): void;
  remove(): void;
  fail(error: unknown): void;
  /** Its own settings: the name and the key. */
  details: ReactNode;
  /** Settings few need, under Advanced. */
  advanced: ReactNode;
}

/** A sign-in's row, on the ChatGPT account or another the window holds. */
function AccountRow({
  account,
  accountId,
  label,
  connectLabel,
  unavailable,
  autoOverflowToWallet,
  saveAutoOverflowToWallet,
  ...row
}: RowProps & {
  account: ChatgptAccount;
  accountId: string;
  label: string;
  connectLabel?: string;
  /** Shown in place of account controls while its sign-in is missing or still being checked. */
  unavailable?: { status?: RowStatus; notice?: ReactNode };
  autoOverflowToWallet?: boolean;
  saveAutoOverflowToWallet?(enabled: boolean): Promise<boolean>;
}) {
  const { status, act } = account;
  const signedIn = !unavailable && !!status?.signedIn && status.ready;
  const billing = useAccountBilling(signedIn ? accountId : undefined);
  const limits = useAccountLimits(signedIn ? accountId : undefined);
  const wallet = useAccountWallet(signedIn ? accountId : undefined);
  const supportsWallet = !!row.preset?.wallet;
  if (unavailable)
    return <ProviderRow {...row} status={unavailable.status} notice={unavailable.notice} />;
  return (
    <ProviderRow
      {...row}
      status={rowStatus(row.group, row.catalog, account)}
      summaryExtra={
        !row.open && signedIn ? (
          wallet ? (
            <ProviderWalletInline wallet={wallet} />
          ) : limits ? (
            <ProviderLimitsInline limits={limits} />
          ) : undefined
        ) : undefined
      }
      action={
        // Open, the row shows the account's own controls instead.
        !row.open && status && !status.unavailable && !status.pending && !signedIn ? (
          !status.signedIn || status.requiresReauth ? (
            <button
              type="button"
              disabled={account.phase !== null}
              onClick={() => void act('begin')}
            >
              {status.signedIn ? 'Sign in again' : 'Sign in'}
            </button>
          ) : (
            <button
              type="button"
              disabled={account.phase !== null}
              onClick={() => {
                void act('sign_out');
              }}
            >
              Sign out
            </button>
          )
        ) : undefined
      }
      account={
        <>
          <AccountControls
            account={account}
            label={label}
            connectLabel={connectLabel}
            heading={false}
          />
          {signedIn && wallet && (
            <ProviderWalletCard
              wallet={wallet}
              autoOverflow={supportsWallet ? autoOverflowToWallet : undefined}
              onAutoOverflowChange={
                supportsWallet && saveAutoOverflowToWallet
                  ? (enabled) => {
                      void saveAutoOverflowToWallet(enabled);
                    }
                  : undefined
              }
              savingOverflow={row.saving}
            />
          )}
          {signedIn && billing && (
            <ProviderBillingCard key={`${billing.account}:${billing.signIn}`} billing={billing} />
          )}
          {signedIn && limits && <ProviderLimitsCard limits={limits} />}
        </>
      }
    />
  );
}

/** An OAuth account's row (`crates/core/src/oauth.rs`), with the account's state. */
function OAuthRow({
  account,
  unavailable,
  autoOverflowToWallet,
  saveAutoOverflowToWallet,
  ...row
}: RowProps & {
  account: string;
  label: string;
  unavailable?: { status?: RowStatus; notice?: ReactNode };
  autoOverflowToWallet?: boolean;
  saveAutoOverflowToWallet?(enabled: boolean): Promise<boolean>;
}) {
  return (
    <AccountRow
      {...row}
      account={useSignIn(account, !unavailable)}
      accountId={account}
      unavailable={unavailable}
      autoOverflowToWallet={autoOverflowToWallet}
      saveAutoOverflowToWallet={saveAutoOverflowToWallet}
    />
  );
}

/**
 * One provider, or one sign-in's providers: its logo, name and how it
 * stands, which opens on its settings, its order, and Remove.
 */
function ProviderRow({
  group,
  preset,
  mark,
  open,
  toggle,
  catalog,
  using,
  saving,
  first,
  last,
  move,
  remove,
  fail,
  details,
  advanced,
  status: given,
  summaryExtra,
  action,
  account,
  notice,
}: RowProps & {
  status?: RowStatus;
  /** Compact metadata shown beside the chevron while collapsed (e.g. usage limits summary). */
  summaryExtra?: ReactNode;
  /** What to do about its state, beside it: Sign in. */
  action?: ReactNode;
  /** Its sign-in's controls. */
  account?: ReactNode;
  notice?: ReactNode;
}) {
  const [provider] = group;
  const name = provider.name || provider.id;
  // A search reads every provider's settings, so every row shows them while it does.
  const searching = useSettingsSearching();
  const shown = open || searching;
  const [confirming, setConfirming] = useState(false);
  const [checking, setChecking] = useState(false);
  const local = preset?.connect === 'local';
  const status = given ?? rowStatus(group, catalog, undefined, local);
  const detailsId = `provider-details-${provider.id}`;
  const confirm = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (confirming) confirm.current?.focus();
  }, [confirming]);
  return (
    <SettingsGroup
      title={name}
      untitled
      className="provider-row"
      data-provider={provider.id}
      data-open={shown || undefined}
    >
      {/* The row's own heading: search shows it with any of its settings that match. */}
      <div
        className="provider-line"
        data-group-heading
        onClick={(event) => {
          // The whole line opens the row, but for the controls on it.
          if (!(event.target as Element).closest('button')) toggle();
        }}
      >
        <button
          type="button"
          className="provider-summary"
          aria-expanded={shown}
          aria-controls={detailsId}
          onClick={toggle}
        >
          <ProviderIcon preset={mark} name={name} />
          <span className="provider-title">
            <span className="provider-name">
              {name}
              {preset?.experimental && <span className="settings-badge">Experimental</span>}
            </span>
            <span className="provider-status" data-tone={status.tone}>
              {status.text}
            </span>
          </span>
        </button>
        {summaryExtra}
        {action}
        <svg className="provider-chevron" viewBox="0 0 16 16" aria-hidden="true">
          <path d="M6 4l4 4-4 4" />
        </svg>
      </div>
      {shown && (
        <SettingsGroup title={name} untitled className="provider-details" id={detailsId}>
          {notice}
          {preset && <PresetNotice preset={preset} fail={fail} />}
          {account}
          {details}
          {status.error && (
            <ErrorDetails
              message={problemText(status.error, {
                name,
                baseUrl: provider.baseUrl,
                local,
              })}
              detail={status.error}
            />
          )}
          {advanced || group.length > 1 ? (
            <details className="settings-more" open={searching || undefined}>
              <summary>Advanced</summary>
              <div className="provider-advanced">
                {advanced}
                <p className="muted">
                  Its models read as <code>{provider.id}/model</code>, through the {apiList(group)}{' '}
                  API{group.length > 1 && 's'}.
                </p>
              </div>
            </details>
          ) : null}
          {confirming ? (
            <div className="provider-confirm" role="group" aria-label={`Remove ${name}`}>
              <p>
                {using === 1 ? '1 thread uses' : `${using} threads use`} {name}. It will need
                another model to keep working.
              </p>
              <div className="row">
                <button type="button" onClick={() => setConfirming(false)}>
                  Cancel
                </button>
                <button
                  ref={confirm}
                  type="button"
                  className="danger"
                  disabled={saving}
                  onClick={remove}
                >
                  Remove {name}
                </button>
              </div>
            </div>
          ) : (
            <div className="row provider-actions">
              <button
                type="button"
                disabled={saving || checking}
                onClick={() => {
                  setChecking(true);
                  void catalog.refetch().finally(() => setChecking(false));
                }}
              >
                {checking ? 'Checking…' : 'Check again'}
              </button>
              <button
                type="button"
                disabled={saving || first}
                aria-label={`Move ${provider.id} up`}
                onClick={() => move(-1)}
              >
                Move up
              </button>
              <button
                type="button"
                disabled={saving || last}
                aria-label={`Move ${provider.id} down`}
                onClick={() => move(1)}
              >
                Move down
              </button>
              <button
                type="button"
                className="danger"
                disabled={saving}
                aria-label={`Remove ${provider.id}`}
                onClick={() => (using > 0 ? setConfirming(true) : remove())}
              >
                Remove
              </button>
            </div>
          )}
        </SettingsGroup>
      )}
    </SettingsGroup>
  );
}

/**
 * A text input that stages each edit and saves on blur or Enter when its
 * value differs from the saved one. Keyed by the saved value, so a save or
 * an outside change shows at once while typing never remounts it.
 */
function Field({
  label,
  saved,
  value,
  disabled,
  edit,
  commit,
  type,
  placeholder,
  autoFocus,
  allowEmpty = false,
}: {
  label: string;
  saved: string | undefined;
  value: string;
  disabled: boolean;
  edit(value: string): void;
  commit(value: string): void;
  type?: string;
  placeholder?: string;
  autoFocus?: boolean;
  /** An empty value is one to save too, such as a name that falls back to the id. */
  allowEmpty?: boolean;
}) {
  return (
    <input
      key={saved ?? ''}
      aria-label={label}
      type={type}
      placeholder={placeholder}
      autoFocus={autoFocus}
      defaultValue={value}
      disabled={disabled}
      spellCheck={false}
      onChange={(event) => {
        const next = event.target.value.trim();
        if (next || allowEmpty) edit(next);
      }}
      onBlur={(event) => {
        const next = event.target.value.trim();
        if ((next || allowEmpty) && next !== (saved ?? '')) commit(next);
      }}
      onKeyDown={(event) => {
        if (event.key === 'Enter' && !imeKey(event.nativeEvent))
          (event.target as HTMLInputElement).blur();
      }}
    />
  );
}

/**
 * A provider's credential. A saved stored key shows only that it is set,
 * until Replace opens an empty field for a new one; what shows comes from
 * the saved credential, so the field stays while a draft is typed. A key
 * read from the environment or a file says where.
 */
function CredentialField({
  provider,
  saved,
  disabled,
  edit,
  commit,
}: {
  provider: ProviderConfig;
  saved: string | undefined;
  disabled: boolean;
  edit(credential: string): void;
  commit(credential: string): void;
}) {
  const [replacing, setReplacing] = useState(false);
  const stored =
    !!saved &&
    (saved === 'token' || saved.startsWith('token:') || /^session:key-[0-9a-f]{8}-/.test(saved));
  const reference = !!saved && /^(env|file):\S/.test(saved) ? saved : '';
  if ((stored || reference) && !replacing)
    return (
      <span className="row credential-shown">
        <span className={stored ? 'credential-mask' : undefined}>
          {stored ? (
            'Stored'
          ) : reference.startsWith('env:') ? (
            <>
              From the environment variable <code>{reference.slice(4)}</code>
            </>
          ) : (
            <>
              From the file <code>{reference.slice(5)}</code>
            </>
          )}
        </span>
        <button
          type="button"
          disabled={disabled}
          aria-label={`Replace ${provider.id} key`}
          onClick={() => {
            setReplacing(true);
          }}
        >
          {stored ? 'Replace' : 'Change'}
        </button>
      </span>
    );
  // A key is never put back in a field: one typed and not yet saved shows as dots, empty.
  const secret = stored || provider.credential.startsWith('token');
  return (
    <Field
      label={`${provider.id} key`}
      saved={stored || reference ? '' : saved}
      value={secret || reference ? '' : provider.credential}
      type={secret || replacing ? 'password' : undefined}
      placeholder="A key, env:VAR, file:PATH, or none"
      autoFocus={replacing}
      disabled={disabled}
      edit={(text) => edit(credentialFrom(text))}
      commit={(text) => {
        setReplacing(false);
        commit(credentialFrom(text));
      }}
    />
  );
}
