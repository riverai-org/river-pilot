import { openWebUrl, safeWebUrl } from './openLink';
import {
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import { act as send, backend } from './api';
import { ProviderGlyph, ProviderGuide, ProviderSheet } from './ProviderSheet';
import { SavedResets } from './SavedResets';
import { AddProvider, type SheetOpening } from './AddProvider';
import {
  AccountControls,
  ChatgptUsageLink,
  planName,
  readyChatgpt,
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
import { modelEffort, rankModels, windowLabel } from './models';
import { modelCount, problemLabel, problemOf, problemText } from './providerCheck';
import { useProviderChoices } from './ProviderChoices';
import { groupLead, providerGroups } from './providerGroups';
import { ProviderBillingCard } from './ProviderBillingCard';
import { refreshProviderBilling, useAccountBilling } from './providerBilling';
import { refreshSharing } from './sharingOffers';
import {
  CreditBalance,
  LastChecked,
  ProviderLimitsInline,
  ProviderLimitPools,
  RefreshButton,
} from './UsageLimits';
import { refreshProviderLimits, useProviderLimits } from './providerLimits';
import { ProviderWalletCard, ProviderWalletInline } from './ProviderWallet';
import { ReferralCard } from './ReferralChip';
import { refreshProviderWallets, useAccountWallet } from './providerWallets';
import { markPreset, ProviderIcon } from './ProviderIcon';
import { SettingsGroup, useSettingsSearching } from './settingsSearch';
import type {
  ModelList,
  ModelOption,
  ProviderApi,
  ProviderConfig,
  ProviderLimits,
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

/** Clears the cached preset list between tests. */
export function resetPresetCacheForTest() {
  presetCache = undefined;
}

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

/** ChatGPT and the River Pilot plan each use one sign-in per computer. */
export function singleAccountProvider(
  preset: ProviderPreset,
  providers: readonly ProviderConfig[],
) {
  const hosted = preset.billing?.product === 'river_pilot';
  if (!preset.signIn || (!hosted && preset.signIn !== 'chatgpt')) return undefined;
  const original = providers.find((provider) => accountOf(provider) === preset.signIn);
  if (original || !hosted) return original;
  // Older builds could add more accounts. The original may have been removed.
  return providers.find((provider) => provider.preset === preset.id && accountOf(provider));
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
  /** The same entries the summary counts, including cached results after a failed refresh. */
  models?: ModelList['models'];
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
    if (status.appealUrl) return { text: 'Account blocked', tone: 'warn' };
    if (status.requiresReauth) return { text: 'Sign in again', tone: 'warn' };
    if (!status.ready) return { text: 'Account not ready', tone: 'warn' };
  }
  const error = catalog.list?.errors.find((entry) => ids.has(entry.endpoint))?.error;
  const identity = account
    ? planName(account.status?.plan) || account.status?.email || 'Signed in'
    : '';
  const who = identity ? `${identity} · ` : '';
  const models = groupModels(group, catalog.list);
  if (error) return { text: `${who}${problemLabel(error, local)}`, tone: 'error', error, models };
  const unavailable = catalog.list?.unavailable?.find((entry) => ids.has(entry.provider));
  if (unavailable && !account)
    return {
      text: problemLabel(unavailable.reason, local),
      tone: 'warn',
      error: unavailable.reason,
    };
  const count = models.length;
  if (catalog.loading?.some((id) => ids.has(id)) || (!catalog.list && catalog.refreshing))
    return { text: `${who}Loading models…`, tone: 'quiet' };
  if (!catalog.list) return { text: account ? 'Signed in' : '', tone: 'quiet' };
  if (count === 0) return { text: `${who}No models listed`, tone: 'warn' };
  return { text: identity || 'Connected', tone: 'ok', models };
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

/** The model new threads start on, as Settings holds it: the Providers page shows and sets it. */
export interface DefaultModelSetting {
  /** The reference saved, with an edit not saved yet over it. */
  current: string;
  /** Saves another; true once the host has it. */
  set(model: string): Promise<boolean>;
}

/** Whether `model`, a list entry, is one of the group `ids` lead by `ids[0]`. */
function inGroup(model: ModelOption, ids: readonly string[]): boolean {
  return model.group
    ? model.group === ids[0]
    : ids.includes(model.endpoint ?? model.provider ?? '');
}

/**
 * The provider list: one row a provider, which says how it stands, what is
 * left of its usage and how many models it offers, and opens on its own page; and
 * "Add provider", which adds one after checking it. The providers one
 * sign-in adds show as one row and are removed together
 * (`providerGroups`). `providers` holds unsaved edits over `saved`; a field
 * stages its edit as it is typed and saves it on blur, as Settings' other
 * fields do.
 */
export function ProviderSettings({
  toolbar,
  initialProvider,
  adding: controlledAdding,
  setAdding: setControlledAdding,
  page: controlledPage,
  setPage: setControlledPage,
  defaultModel,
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
  toolbar?: HTMLElement | null;
  initialProvider?: string;
  adding?: boolean;
  setAdding?(open: boolean): void;
  /** The provider whose page shows, by its group's lead; Settings holds it to draw the way back. */
  page?: string | null;
  setPage?(id: string | null): void;
  defaultModel?: DefaultModelSetting;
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
  /** The threads there are, to say which use a provider. */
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
  const [localAdding, setLocalAdding] = useState(false);
  const adding = controlledAdding ?? localAdding;
  const setAdding = setControlledAdding ?? setLocalAdding;
  // How the sheet opens: on one way to connect, or on a provider found already.
  const [opening, setOpening] = useState<SheetOpening>({});
  const openSheet = (how: SheetOpening = {}) => {
    setOpening(how);
    setAdding(true);
  };
  const closeSheet = () => {
    setOpening({});
    setAdding(false);
  };
  const [localPage, setLocalPage] = useState<string | null>(null);
  const open = controlledPage === undefined ? localPage : controlledPage;
  const setOpen = setControlledPage ?? setLocalPage;
  // A search reads every provider's settings, so every row shows them while it does.
  const searching = useSettingsSearching();
  const list = useRef<HTMLDivElement>(null);
  // A migration can outlive its sheet, but only this page can finish the removal.
  const removal = useRef<RemovalState | null>(null);
  useLayoutEffect(() => {
    removal.current = { defaultModel, threads, models: catalog.list?.models ?? [] };
    return () => {
      removal.current = null;
    };
  });
  // The list as it stands now, for work the sheet finishes after the render
  // that started it, such as taking back a sign-in canceled as it closed.
  const latest = useRef(providers);
  useLayoutEffect(() => {
    latest.current = providers;
  });
  // How each row stands, as it says: the list counts the ones that need the user.
  const [tones, setTones] = useState<Record<string, RowStatus['tone']>>({});
  const report = useCallback(
    (id: string, tone: RowStatus['tone']) =>
      setTones((current) => (current[id] === tone ? current : { ...current, [id]: tone })),
    [],
  );
  // The row just added, marked for a moment.
  const [added, setAdded] = useState<string | null>(null);
  const changed = (index: number, change: Partial<ProviderConfig>) =>
    providers.map((provider, at) => (at === index ? { ...provider, ...change } : provider));
  const keyBacked = (account: string | undefined) => !!account?.match(/^key-[0-9a-f]{8}-/);
  const update = (index: number, change: Partial<ProviderConfig>) =>
    void save(changed(index, change));
  const removeProviders = (ids: readonly string[]) =>
    save(latest.current.filter((provider) => !ids.includes(provider.id)));
  const savedOf = (id: string) => saved.find((provider) => provider.id === id);
  // Sets up a missing sign-in for `provider`'s account from its preset.
  const repair = (preset: ProviderPreset, provider: ProviderConfig) => {
    const account = accountOf(provider);
    const signIn = presetSignIn(preset, account, provider.name || account);
    return signIn && (() => void saveSignIn(account, signIn));
  };
  const groups = providerGroups(providers);
  const readings = useProviderLimits();
  const refresh = () =>
    Promise.allSettled([
      catalog.refetch(),
      refreshProviderLimits(true),
      refreshProviderBilling(),
      refreshProviderWallets(true),
      refreshSharing(),
    ]);
  // Back on the list, the row a sheet named has the focus.
  const reveal = (id: string) => {
    setOpen(null);
    requestAnimationFrame(() => {
      const row = list.current?.querySelector<HTMLElement>(`[data-provider="${id}"]`);
      row?.scrollIntoView({ block: 'nearest' });
      row?.querySelector<HTMLElement>('.provider-summary')?.focus();
    });
  };
  // Open the page of the group the status bar or a notice linked to.
  const openLinked = useEffectEvent((id: string) => {
    const lead = groupLead(latest.current, id);
    if (lead) setOpen(lead.id);
  });
  useEffect(() => {
    if (initialProvider) openLinked(initialProvider);
  }, [initialProvider]);
  const paging = !searching && groups.some(([lead]) => lead.id === open);
  const add = (
    <button
      type="button"
      data-search="providers.add"
      disabled={saving || !addable}
      onClick={() => openSheet()}
    >
      <ProviderGlyph name="add" />
      Add provider
    </button>
  );
  // A provider's page keeps Refresh, which reads its usage and plan again too.
  const tools = groups.length > 0 && (
    <div className="provider-intro">
      <RefreshButton label="Refresh providers" disabled={saving} refresh={refresh} />
      {!paging && add}
    </div>
  );
  const need = groups.filter(([lead]) => tones[lead.id] === 'warn' || tones[lead.id] === 'error');
  const rows = groups.map((group) => {
    const [provider] = group;
    if (paging && provider.id !== open) return null;
    const index = providers.indexOf(provider);
    const preset = presets?.find((entry) => entry.id === provider.preset);
    const account = provider.credential.startsWith('session:')
      ? provider.credential.slice('session:'.length)
      : undefined;
    const ids = group.map(({ id }) => id);
    const row = {
      group,
      preset,
      mark: markPreset(provider, presets),
      mode: paging ? ('page' as const) : ('row' as const),
      toggle: () => setOpen(provider.id),
      catalog,
      using: threadsUsing(ids, threads),
      others: (catalog.list?.models ?? []).filter((model) => !inGroup(model, ids)),
      defaultModel,
      saving,
      flash: added === provider.id,
      refresh,
      report,
      currentState: () => removal.current,
      remove: () => {
        if (open === provider.id) setOpen(null);
        void removeProviders(ids);
      },
      fail,
      nameField: (
        <label className="provider-name-field" data-search={`providers.${provider.id}.name`}>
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
      ),
      credential: (!account || keyBacked(account)) && (
        <label data-search={`providers.${provider.id}.credential`}>
          <span>Key</span>
          <CredentialField
            provider={provider}
            saved={savedOf(provider.id)?.credential}
            disabled={saving}
            edit={(credential) => stage(changed(index, { credential, tokenId: undefined }))}
            commit={(credential) => update(index, { credential, tokenId: undefined })}
          />
        </label>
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
    const disabled = !!missing || out === undefined || (account === 'chatgpt' && !chatgptOffered);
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
                {!fix && !out && account !== 'chatgpt' && ' Remove this provider and add it again.'}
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
        limits={readings?.find((entry) => entry.account === account)}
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
        limits={readings?.find((entry) => entry.account === account)}
        label={label}
        unavailable={unavailable}
        autoOverflowToWallet={autoOverflowToWallet}
        saveAutoOverflowToWallet={saveAutoOverflowToWallet}
      />
    );
  });
  return (
    <>
      <SettingsGroup>
        {toolbar ? createPortal(tools, toolbar) : tools}
        {groups.length === 0 ? (
          <ProviderEmpty presets={addable} adding={!saving && !!addable} add={openSheet} />
        ) : paging ? (
          rows
        ) : (
          <>
            {/* Said only when a row needs the user: how many do. */}
            {!searching && need.length > 0 && (
              <div className="provider-listhead">
                <span className="provider-liststate" role="status" data-tone="warn">
                  {need.length} need{need.length === 1 ? 's' : ''} you
                </span>
              </div>
            )}
            <div className="provider-list" ref={list}>
              {!searching && (
                <div className="provider-cols" aria-hidden="true">
                  <span>Provider</span>
                  <span>Models</span>
                  <span>Usage left</span>
                </div>
              )}
              {rows}
            </div>
          </>
        )}
        {catalog.error && <p role="alert">{catalog.error}</p>}
        <ProviderGuide />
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
          first={opening.first}
          defaultModel={defaultModel}
          add={async (added, signIn) => {
            if (signIn && !(await saveSignIn(signIn.account, signIn.config))) return false;
            return save([...latest.current, ...added]);
          }}
          remove={removeProviders}
          show={(id, source) => {
            closeSheet();
            // The one account there is opens on its page; one just added shows in the list.
            if (source === 'existing') return setOpen(id);
            setAdded(id);
            reveal(id);
          }}
          close={closeSheet}
          fail={fail}
        />
      )}
    </>
  );
}

/**
 * No provider yet, as setup's Connect step offers them: each first-run sign-in, in its offer's
 * card where it has one, then a button each for the next few providers and "More providers".
 */
function ProviderEmpty({
  presets,
  adding,
  add,
}: {
  presets: ProviderPreset[] | undefined;
  adding: boolean;
  add(how: SheetOpening): void;
}) {
  const signIns = (presets ?? []).filter((preset) => preset.firstRun && preset.signIn);
  const signIn = (preset: ProviderPreset, label = `Sign in to ${preset.name}`) => (
    <button
      key={preset.id}
      type="button"
      className="primary"
      disabled={!adding}
      onClick={() => add({ first: preset })}
    >
      {label}
    </button>
  );
  const { subtitle, lead } = useProviderChoices({
    signIns,
    presets,
    providers: NO_PROVIDERS,
    busy: !adding,
    signInButton: signIn,
    add,
  });
  return (
    <div className="provider-empty">
      <h4>Connect a provider</h4>
      <p role="status">{subtitle}</p>
      {lead}
    </div>
  );
}

/** The providers of a host that has none, the same list at every render. */
const NO_PROVIDERS: readonly ProviderConfig[] = [];

interface RowProps {
  group: ProviderConfig[];
  preset: ProviderPreset | undefined;
  /** The preset whose mark it shows (`markPreset`). */
  mark: ProviderPreset | undefined;
  /** A row of the list, or the one provider's page. */
  mode: 'row' | 'page';
  /** Opens its page. */
  toggle(): void;
  catalog: ProviderCatalog;
  /** The threads that use it, which removing it leaves without a model. */
  using: Thread[];
  /** The models the other providers list, where those threads can go. */
  others: ModelOption[];
  defaultModel: DefaultModelSetting | undefined;
  saving: boolean;
  /** Just added: marked for a moment. */
  flash: boolean;
  /** Checks every provider again. */
  refresh(): Promise<unknown>;
  /** Tells the list how it stands. */
  report(id: string, tone: RowStatus['tone']): void;
  currentState(): RemovalState | null;
  remove(): void;
  fail(error: unknown): void;
  nameField: ReactNode;
  credential: ReactNode;
  /** Its address, where it has one of its own. */
  advanced: ReactNode;
}

/** A sign-in's row, on the ChatGPT account or another the window holds. */
function AccountRow({
  account,
  accountId,
  limits,
  label,
  connectLabel,
  unavailable,
  autoOverflowToWallet,
  saveAutoOverflowToWallet,
  ...row
}: RowProps & {
  account: ChatgptAccount;
  accountId: string;
  limits?: ProviderLimits;
  label: string;
  connectLabel?: string;
  /** Shown in place of account controls while its sign-in is missing or still being checked. */
  unavailable?: { status?: RowStatus; notice?: ReactNode };
  autoOverflowToWallet?: boolean;
  saveAutoOverflowToWallet?(enabled: boolean): Promise<boolean>;
}) {
  const searching = useSettingsSearching();
  const { status, act } = account;
  const signedIn = !unavailable && !!status?.signedIn && status.ready;
  const billing = useAccountBilling(signedIn ? accountId : undefined);
  const identity = !unavailable && readyChatgpt(account);
  const wallet = useAccountWallet(signedIn ? accountId : undefined);
  const supportsWallet = !!row.preset?.wallet;
  if (unavailable)
    return <ProviderRow {...row} status={unavailable.status} notice={unavailable.notice} />;
  const paged = row.mode === 'page' || searching;
  // Its page shows each limit in full, with when it resets; a row, what is left of them.
  const meters =
    row.mode === 'page' && !!limits && (limits.windows.length > 0 || !!limits.pools?.length);
  return (
    <ProviderRow
      {...row}
      status={rowStatus(row.group, row.catalog, account)}
      footer={identity && limits && !limits.credits && <LastChecked limits={limits} />}
      summaryExtra={
        identity && limits ? (
          !meters && <ProviderLimitsInline limits={limits} />
        ) : !paged && signedIn && wallet ? (
          <ProviderWalletInline wallet={wallet} />
        ) : undefined
      }
      action={
        // On its page, the account's own controls do this.
        !paged &&
        status &&
        !status.unavailable &&
        !status.appealUrl &&
        !status.pending &&
        !signedIn ? (
          !status.signedIn || status.requiresReauth ? (
            <button
              type="button"
              className="primary"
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
        ) : !paged && signedIn && wallet?.lowBalance && wallet.canTopUp ? (
          <button type="button" onClick={row.toggle}>
            Add credit
          </button>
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
          {identity && limits && (meters || !!limits.pools?.length) && (
            <ProviderLimitPools limits={limits} />
          )}
          {identity && limits && <CreditBalance limits={limits} />}
          {identity && accountId === 'chatgpt' && !limits && (
            <div className="usage-missing">
              <span>No usage reading yet</span>
              <ChatgptUsageLink />
            </div>
          )}
          {accountId === 'chatgpt' && identity && <SavedResets />}
          {accountId === 'chatgpt' && identity && (
            <details className="settings-more usage-history" open={searching || undefined}>
              <summary>Credits and history</summary>
              {limits && <ChatgptUsageLink />}
              <p className="muted">
                Use the same account and workspace in your browser. River Pilot shows the last
                reading from ChatGPT for up to 15 minutes. For history, open Codex in ChatGPT
                Desktop and go to Settings → Usage &amp; billing.
              </p>
              <p className="muted">
                For credit usage, choose Analytics → Credits history. Under Usage limit resets,
                choose Available to see limit resets and expiration dates, or History for resets
                received or used in the past 30 days. Paid and global resets aren’t listed there.
              </p>
            </details>
          )}
          {signedIn && !!row.preset?.referral && <ReferralCard account={accountId} />}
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
  limits?: ProviderLimits;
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
 * One provider, or one sign-in's providers. In the list, a row: its logo,
 * name and status, any action to fix a problem, model count and usage left.
 * Open the row for its account or connection, models, threads and Remove.
 */
function ProviderRow({
  group,
  preset,
  mark,
  mode,
  toggle,
  catalog,
  using,
  others,
  defaultModel,
  saving,
  flash,
  refresh,
  report,
  currentState,
  remove,
  fail,
  nameField,
  credential,
  advanced,
  status: given,
  summaryExtra,
  action,
  account,
  notice,
  footer,
}: RowProps & {
  status?: RowStatus;
  footer?: ReactNode;
  /** Usage meters or wallet summary beside the provider name. */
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
  const paged = mode === 'page';
  const [removing, setRemoving] = useState(false);
  const local = preset?.connect === 'local';
  const status = given ?? rowStatus(group, catalog, undefined, local);
  const detailsId = `provider-details-${provider.id}`;
  const tell = useEffectEvent(() => report(provider.id, status.tone));
  useEffect(() => {
    tell();
  }, [status.tone]);
  const problem = status.error && !account ? problemOf(status.error) : undefined;
  // What a row offers to do about what is wrong with it.
  const fix =
    action ??
    (!paged && !searching && problem ? (
      problem === 'key' || problem === 'env' ? (
        <button type="button" className="primary" onClick={toggle}>
          {problem === 'key' ? 'Replace key' : 'Change key'}
        </button>
      ) : (
        <button type="button" disabled={catalog.refreshing} onClick={() => void refresh()}>
          Check again
        </button>
      )
    ) : undefined);
  const askRemove = () => (using.length > 0 ? setRemoving(true) : remove());
  const badges = preset?.experimental && <span className="settings-badge">Experimental</span>;
  const details = (paged || searching) && (
    <>
      <SettingsGroup title={name} untitled className="provider-details" id={detailsId}>
        {notice}
        {preset && <PresetNotice preset={preset} fail={fail} />}
        {account && <div className="provider-account">{account}</div>}
        {status.error && (
          <ErrorDetails
            message={problemText(status.error, { name, baseUrl: provider.baseUrl, local })}
            detail={status.error}
          />
        )}
        <div className="provider-section provider-connection">
          <h5 className="provider-kicker" data-group-heading>
            {account ? 'Details' : 'Connection'}
          </h5>
          {/* A group of its own, so a search shows the one field it finds. */}
          <SettingsGroup
            title={account ? 'Details' : 'Connection'}
            untitled
            className="provider-card provider-fields"
          >
            {credential}
            {nameField}
            {advanced}
            <p className="muted">
              Its models read as <code>{provider.id}/model</code>, through the {apiList(group)} API
              {group.length > 1 && 's'}.
            </p>
          </SettingsGroup>
        </div>
        {!!status.models?.length && (
          <ProviderModels
            group={provider.id}
            name={name}
            models={status.models}
            stale={!!(status.error || catalog.error)}
            using={using}
            defaultModel={defaultModel}
            saving={saving}
          />
        )}
        {paged && using.length > 0 && (
          <div className="provider-section provider-threads">
            <h5 className="provider-kicker">
              Used by {using.length === 1 ? '1 thread' : `${using.length} threads`}
            </h5>
            <ul className="provider-card" aria-label={`Threads on ${name}`}>
              {using.map((thread) => (
                <li key={thread.id}>
                  <ProviderGlyph name="thread" />
                  <span>{thread.title}</span>
                  <code>{thread.model.slice(thread.model.indexOf('/') + 1)}</code>
                </li>
              ))}
            </ul>
          </div>
        )}
        {footer}
      </SettingsGroup>
      <div className="provider-danger" data-search="Remove">
        <span className="muted">
          {using.length === 0
            ? `No thread uses ${name}.`
            : `${using.length === 1 ? '1 thread uses' : `${using.length} threads use`} ${name}.`}
        </span>
        <button
          type="button"
          className="danger"
          disabled={saving || removing}
          aria-label={`Remove ${provider.id}`}
          onClick={askRemove}
        >
          <ProviderGlyph name="remove" />
          Remove
        </button>
      </div>
    </>
  );
  const confirm = removing && (
    <RemoveProvider
      name={name}
      ids={group.map(({ id }) => id)}
      using={using}
      others={others}
      providers={catalog.list?.providers}
      defaultModel={defaultModel}
      saving={saving}
      currentState={currentState}
      remove={remove}
      close={() => setRemoving(false)}
      fail={fail}
    />
  );
  if (paged)
    return (
      <SettingsGroup
        title={name}
        untitled
        className="provider-page"
        data-provider={provider.id}
        data-search-also={summaryExtra ? 'Usage limits' : undefined}
      >
        <div className="provider-hero" data-group-heading>
          <ProviderIcon preset={mark} name={name} />
          <div className="provider-title">
            <h4 className="provider-name">
              {name}
              {badges}
            </h4>
            <span className="provider-status" data-tone={status.tone}>
              {status.text}
              {status.tone === 'ok' && status.models && ` · ${modelCount(status.models.length)}`}
            </span>
          </div>
          {summaryExtra}
        </div>
        {details}
        {confirm}
      </SettingsGroup>
    );
  return (
    <SettingsGroup
      title={name}
      untitled
      className="provider-row"
      data-provider={provider.id}
      data-search-also={summaryExtra ? 'Usage limits' : undefined}
      data-open={searching || undefined}
      data-tone={status.tone === 'warn' || status.tone === 'error' ? status.tone : undefined}
      data-added={flash || undefined}
    >
      {/* The row's own heading: search shows it with any of its settings that match. */}
      <div
        className="provider-line"
        data-group-heading
        onClick={(event) => {
          // The whole line opens its page, but for the controls on it.
          if (!(event.target as Element).closest('button')) toggle();
        }}
      >
        <button
          type="button"
          className="provider-summary"
          aria-expanded={searching ? true : undefined}
          aria-controls={searching ? detailsId : undefined}
          onClick={toggle}
        >
          <ProviderIcon preset={mark} name={name} />
          <span className="provider-title">
            <span className="provider-name">
              {name}
              {badges}
            </span>
            <span className="provider-status" data-tone={status.tone}>
              {status.text}
            </span>
          </span>
        </button>
        {fix && <span className="provider-fix">{fix}</span>}
        <span className="provider-count">{status.models && modelCount(status.models.length)}</span>
        <span className="provider-usage">{summaryExtra}</span>
        <svg className="provider-chevron" viewBox="0 0 16 16" aria-hidden="true">
          <path d="M6 4l4 4-4 4" />
        </svg>
      </div>
      {details}
      {confirm}
    </SettingsGroup>
  );
}

interface RemovalState {
  defaultModel: DefaultModelSetting | undefined;
  threads: readonly Thread[];
  models: readonly ModelOption[];
}

/**
 * Asks before removing a provider that threads use, and where they go: each
 * to a model another provider lists, the same model first. New threads
 * follow when their model was its own.
 */
function RemoveProvider({
  name,
  ids,
  using,
  others,
  providers,
  defaultModel,
  saving,
  currentState,
  remove,
  close,
  fail,
}: {
  name: string;
  ids: readonly string[];
  using: Thread[];
  others: ModelOption[];
  /** The host's providers in their order, as the model list names them. */
  providers: string[] | undefined;
  defaultModel: DefaultModelSetting | undefined;
  saving: boolean;
  currentState(): RemovalState | null;
  remove(): void;
  close(): void;
  fail(error: unknown): void;
}) {
  const rows = rankModels(others, '', [], [], providers);
  // The same model on another provider, else the first there is.
  const next = (model: string, choices = rows) => {
    const served = model.slice(model.indexOf('/') + 1);
    return (choices.find((row) => row.model.model === served) ?? choices[0])?.model.id ?? '';
  };
  // Only store explicit choices. Threads and available models can change while the sheet is open.
  const [targets, setTargets] = useState<Record<string, string>>({});
  const moves = using.map((thread) => {
    const choice = targets[thread.id];
    const model =
      choice === '' || rows.some((row) => row.model.id === choice) ? choice : next(thread.model);
    return { thread, model };
  });
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const confirm = useRef<HTMLButtonElement>(null);
  useEffect(() => confirm.current?.focus(), []);
  const ours = (model: string) => ids.some((id) => model.startsWith(`${id}/`));
  const start = defaultModel && ours(defaultModel.current) ? next(defaultModel.current) : '';
  const checkState = () => {
    const state = currentState();
    if (!state) return null;
    const known = new Set(using.map((thread) => thread.id));
    const available = new Set(state.models.map((model) => model.id));
    if (
      threadsUsing(ids, state.threads).some((thread) => !known.has(thread.id)) ||
      moves.some(({ model }) => model && !available.has(model))
    )
      throw new Error('The threads or models changed during removal');
    return state;
  };
  const go = async () => {
    setBusy(true);
    setFailed(false);
    try {
      await Promise.all(
        moves.flatMap(({ thread, model }) => {
          return model
            ? [
                send({
                  action: 'set_model',
                  id: thread.id,
                  model,
                  effort: modelEffort(model, thread.effort),
                }),
              ]
            : [];
        }),
      );
      const state = checkState();
      if (!state) return;
      const latest = state.defaultModel;
      if (latest && ours(latest.current)) {
        const remaining = state.models.filter((model) => !inGroup(model, ids));
        const target = next(latest.current, rankModels(remaining, '', [], [], providers));
        if (target && !(await latest.set(target)))
          throw new Error('The default model was not saved');
        if (!checkState()) return;
      }
    } catch (error) {
      // Nothing is removed while a thread would be left behind.
      fail(error);
      setBusy(false);
      setFailed(true);
      return;
    }
    remove();
  };
  const count = using.length === 1 ? '1 thread uses' : `${using.length} threads use`;
  return (
    <ProviderSheet title={`Remove ${name}?`} close={close}>
      <div className="provider-confirm" role="group" aria-label={`Remove ${name}`}>
        {rows.length === 0 ? (
          <p>
            {count} {name}. It will need another model to keep working.
          </p>
        ) : (
          <>
            <p>
              {count} {name}. Choose what {using.length === 1 ? 'it runs' : 'they run'} on next.
            </p>
            <ul className="provider-moves">
              {moves.map(({ thread, model }) => (
                <li key={thread.id}>
                  <span>{thread.title}</span>
                  <select
                    aria-label={`Model for ${thread.title}`}
                    value={model}
                    disabled={busy}
                    onChange={(event) =>
                      setTargets((current) => ({ ...current, [thread.id]: event.target.value }))
                    }
                  >
                    {rows.map(({ model, bare, group }) => (
                      <option key={model.id} value={model.id}>
                        {bare ? `${model.model} · ${group}` : model.id}
                      </option>
                    ))}
                    <option value="">Leave it without a model</option>
                  </select>
                </li>
              ))}
            </ul>
          </>
        )}
        {start && (
          <p className="muted">
            New threads start on <code>{start}</code> from now on.
          </p>
        )}
        {failed && (
          <p role="alert">Couldn’t move its threads, so nothing was removed. Try again.</p>
        )}
        <div className="row">
          <button type="button" disabled={busy} onClick={close}>
            Cancel
          </button>
          <button
            ref={confirm}
            type="button"
            className="danger"
            disabled={saving || busy}
            onClick={() => void go()}
          >
            Remove {name}
          </button>
        </div>
      </div>
    </ProviderSheet>
  );
}

/** A provider's models, searchable in place: what each can do, and which threads use it. */
function ProviderModels({
  group,
  name,
  models,
  stale,
  using,
  defaultModel,
  saving,
}: {
  group: string;
  name: string;
  models: ModelList['models'];
  stale: boolean;
  using: readonly Thread[];
  defaultModel: DefaultModelSetting | undefined;
  saving: boolean;
}) {
  const [query, setQuery] = useState('');
  const [all, setAll] = useState(false);
  // Older hosts omit group. Disambiguate names across the whole list.
  const rows = rankModels(
    models.map((model) => (model.group ? model : { ...model, group })),
    query.trim(),
    [],
  );
  const few = 6;
  const shown = all || query.trim() ? rows : rows.slice(0, few);
  return (
    <div className="provider-section provider-models">
      <div className="provider-section-head">
        <h5 className="provider-kicker">Models · {models.length}</h5>
        {models.length > few && (
          <input
            type="search"
            aria-label={`Search ${name} models`}
            placeholder="Search models"
            value={query}
            spellCheck={false}
            onChange={(event) => setQuery(event.target.value)}
          />
        )}
      </div>
      {stale && <p className="muted">This list may be out of date.</p>}
      <ul className="provider-card" aria-label={`${name} models`}>
        {shown.map(({ model, bare }) => {
          const threads = using.filter((thread) => thread.model === model.id).length;
          const starts = defaultModel?.current === model.id;
          return (
            <li key={model.id} title={model.id}>
              <code>{bare ? model.model : model.id}</code>
              <span className="provider-caps">
                {starts && <span className="settings-badge provider-leads">New threads</span>}
                {model.defaultContextWindow && (
                  <span>{windowLabel(model.defaultContextWindow)}</span>
                )}
                {model.images && <span>Images</span>}
                {!!model.efforts?.length && <span>Effort</span>}
              </span>
              <span className="muted provider-model-threads">
                {threads > 0 && (threads === 1 ? '1 thread' : `${threads} threads`)}
              </span>
              {defaultModel && (
                <button
                  type="button"
                  className="provider-start"
                  aria-pressed={starts}
                  disabled={saving || starts}
                  title={starts ? 'New threads start on this model' : 'Use for new threads'}
                  aria-label={`Use ${model.id} for new threads`}
                  onClick={() => void defaultModel.set(model.id)}
                >
                  <ProviderGlyph name="star" />
                </button>
              )}
            </li>
          );
        })}
        {shown.length === 0 && <li className="muted">No model matches “{query.trim()}”.</li>}
      </ul>
      {!query.trim() && rows.length > few && (
        <button type="button" className="provider-all" onClick={() => setAll(!all)}>
          {all ? 'Show fewer' : `Show all ${rows.length}`}
        </button>
      )}
    </div>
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
