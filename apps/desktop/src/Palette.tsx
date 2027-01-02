import { Fragment, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { useWaitOwner } from './afterConfirmed';
import { useChatgpt, useSignIn } from './ChatgptControls';
import { DaemonCapabilities } from './hooks';
import { EffortSlider } from './EffortSlider';
import { escapeKey, imeKey } from './keys';
import { focusedComposer } from './splitView';
import { useModelAvailability } from './model-availability';
import { offersNoModels, useModelCatalog } from './model-catalog';
import { isFreeModel, offerView, useOfferTime } from './modelOffer';
import { groupLead } from './providerGroups';
import { cancelled } from './provisional';
import {
  favoriteModels,
  recentModelChoices,
  rememberModelChoices,
  toggleFavoriteModel,
} from './model-favorites';
import {
  groupName,
  effortLabel,
  modelEffort,
  modelEfforts,
  modelName,
  modelParts,
  onePerGroup,
  olderModels,
  rankModels,
  windowLabel,
  type ModelRow,
} from './models';
import { ProviderPromo } from './ProviderPromo';
import { usePresets } from './ProviderSettings';
import {
  consentFor,
  ModelOfferPill,
  ModelSharingAsk,
  NOT_SAVED,
  type SharingConsent,
} from './ProviderSharing';
import { report } from './report';
import {
  seeOffers,
  setSharing,
  useOffersSeen,
  useSharingOffers,
  useSharingToAsk,
} from './sharingOffers';
import type { Config, ModelList, ModelOption, SharingOffer, SharingPromotion } from './types';

/** Like the host, prefer an explicit provider, then the first one serving
 * the ID. A legacy host may omit a provider that lists no models, so it
 * alone can tell whether the prefix names one. */
function exactReference(
  rows: ModelRow[],
  typed: string,
  providers: string[] | null,
  list: ModelList | undefined,
): { id: string; keepTyped?: boolean } | undefined {
  if (rows.some(({ model }) => model.id === typed)) return { id: typed };
  if (!providers || !list) return undefined;
  const matches = list.models.filter((model) => model.model === typed);
  if (!matches.length) return undefined;
  const prefix = providers.find((id) => typed.startsWith(`${id}/`));
  if (!prefix && matches.length === 1 && !list.errors.length) return matches[0];
  for (const provider of prefix ? [prefix] : providers) {
    // A failed listing can leave different cached matches here and on the host.
    if (list.errors.some((error) => error.endpoint === provider)) return undefined;
    const match = matches.find((model) => model.provider === provider);
    if (!match) continue;
    if (!prefix) return match;
    // Default to the exact row, but keep “use as typed” if the host could
    // read the part after the provider as a nickname for a different model.
    const fragment = typed.slice(prefix.length + 1).toLowerCase();
    const keepTyped = list.models.some(
      (model) =>
        model.provider === prefix &&
        model.id !== match.id &&
        (model.model ?? model.id.slice(prefix.length + 1)).toLowerCase().includes(fragment),
    );
    return { id: match.id, keepTyped };
  }
  return undefined;
}

/**
 * The providers a host has, by id, in its order: as its model list says
 * them, or, from a host from before it did, every provider the list names.
 */
export function hostProviders(list: ModelList): string[] {
  if (list.providers) return list.providers;
  return [
    ...new Set(
      [
        ...list.models.map((model) => model.provider ?? ''),
        ...list.errors.map((error) => error.endpoint),
        ...(list.unavailable ?? []).map((entry) => entry.provider),
      ].filter(Boolean),
    ),
  ];
}

/**
 * Why the linked host `hostName` cannot run `model`, a reference to a
 * provider this computer has (`config`) and that host, by its model `list`,
 * lacks, as a favorite chosen on this computer is: such a model is never
 * one to send there. Undefined whenever the host might route it after all,
 * as `Catalog::route` in crates/core/src/providers.rs does: while the list
 * is not loaded or a provider there could not be listed; when a provider
 * there lists the reference, or serves any id that starts as it does (a
 * model id with a slash in it runs on the first provider whose full listing
 * has it, and the picker's list leaves some of those out, as a dated
 * snapshot beside its alias); on a host with one provider, which takes
 * every model; and for any reference that names no provider this computer
 * has. The host's own answer (`model_availability`) decides the rest.
 */
export function unservedOn(
  config: Config,
  list: ModelList | undefined,
  hostName: string,
  model: string,
): string | undefined {
  if (!list || list.errors.length > 0) return undefined;
  const slash = model.indexOf('/');
  if (slash <= 0 || slash === model.length - 1) return undefined;
  const id = model.slice(0, slash);
  const namespace = `${id}/`;
  if (list.models.some((entry) => entry.id === model || (entry.model ?? '').startsWith(namespace)))
    return undefined;
  const providers = hostProviders(list);
  if (providers.length === 1 || providers.includes(id)) return undefined;
  const lead = groupLead(config.providers, id);
  if (!lead) return undefined;
  return `${lead.name || lead.id} isn’t set up on ${hostName}`;
}

/** The window `model` runs with when none is chosen: its first `windowChoices`. */
export function modelWindow(
  config: Config,
  model: string,
  providers: readonly string[] | null,
  list?: ModelList,
): number {
  return windowChoices(config, model, providers, list)[0];
}

// The palette's importers take the label from here, as they did when it lived here.
export { windowLabel };

/**
 * The providers, by id, of the host that runs a thread, as `windowChoices`
 * reads its model by them: this computer's (`host` undefined), else the
 * linked host's, as its model `list` names every one; `null` while they are
 * not known: before that list loads, or from a host older than lists that
 * name them, whose list leaves out a provider that listed no model.
 */
export function windowProviders(
  config: Config,
  host: string | undefined,
  list: ModelList | undefined,
): string[] | null {
  if (!host) return (config.providers ?? []).map((provider) => provider.id);
  return list?.providers ?? null;
}

/**
 * The context windows `model` offers on the host whose provider ids are
 * `providers` (`windowProviders`), as `Config::model_info` in
 * crates/core/src/config.rs reads them there: an exact key, else the
 * longest matching `prefix*`, for the whole `<provider>/<model>` reference
 * first and then, when its provider is one of that host's, for the model id
 * alone. While a linked host's providers are not known (`null`), the
 * reference's prefix is taken to name one of them, as the picker's
 * references do; an exact key for the whole reference still wins.
 */
export function windowChoices(
  config: Config,
  model: string,
  providers: readonly string[] | null,
  list?: ModelList,
): number[] {
  // The serving host only supplies this if it has no configured tiers.
  const listed = list?.models.find((entry) => entry.id === model)?.defaultContextWindow;
  if (listed) return [listed];
  const lookup = (name: string) => {
    const exact = config.models[name];
    if (exact) return exact.contextWindows;
    let best: { length: number; windows: number[] } | undefined;
    for (const [key, info] of Object.entries(config.models)) {
      if (!key.endsWith('*')) continue;
      const prefix = key.slice(0, -1);
      if (name.startsWith(prefix) && prefix.length > (best?.length ?? -1)) {
        best = { length: prefix.length, windows: info.contextWindows };
      }
    }
    return best?.windows;
  };
  const slash = model.indexOf('/');
  const provider = slash > 0 ? model.slice(0, slash) : '';
  const bare =
    provider && (providers === null || providers.includes(provider))
      ? model.slice(slash + 1)
      : undefined;
  return lookup(model) ?? (bare ? lookup(bare) : undefined) ?? fallbackWindows;
}

const fallbackWindows = [200_000, 1_000_000];

/** A cold menu can offer configured tiers immediately, but must not offer
 * fallback overrides before the serving host reports its model defaults. */
export function useWindowChoices(config: Config, model: string, host?: string): number[] {
  const { list, error } = useModelCatalog(config, host);
  const windows = windowChoices(config, model, windowProviders(config, host, list), list);
  // An older hub cannot list models but still accepts its legacy tiers.
  return !list && !error && windows === fallbackWindows ? [] : windows;
}

/** A listed default is not itself a tier the host will accept in set_model.
 * Only keep an explicit choice when switching to a configured tier. */
export function retainedWindow(
  config: Config,
  model: string,
  providers: readonly string[] | null,
  list: ModelList | undefined,
  chosen: number | null,
) {
  return chosen !== null &&
    !list?.models.find((entry) => entry.id === model)?.defaultContextWindow &&
    windowChoices(config, model, providers).includes(chosen)
    ? chosen
    : null;
}

/**
 * The sign-in account the provider of model `id` (listed by `provider`, or
 * named by its reference's prefix) uses, if it uses one.
 */
export function signInOf(config: Config, id: string, provider?: string): string | undefined {
  const slash = id.indexOf('/');
  const named = provider ?? (slash > 0 ? id.slice(0, slash) : undefined);
  const credential = config.providers.find((entry) => entry.id === named)?.credential;
  return credential?.startsWith('session:') ? credential.slice('session:'.length) : undefined;
}

function PaletteSignIn({
  account,
  reason,
  busy,
  label,
}: {
  account: string;
  reason: string;
  busy: boolean;
  label: string;
}) {
  const chatgpt = useChatgpt(account === 'chatgpt');
  const oauth = useSignIn(account, account !== 'chatgpt');
  const { status, phase, error, act } = account === 'chatgpt' ? chatgpt : oauth;
  useEffect(() => {
    if (error) void report(error);
  }, [error]);
  if (!status) return error ? reason : 'Checking sign-in…';
  if (
    status.appealUrl ||
    status.unavailable ||
    status.awaitingCode ||
    (status.signedIn && !status.requiresReauth && !status.pending)
  )
    return reason;
  if (phase === 'begin') return 'Opening your browser…';
  if (status.pending) return 'Finish signing in in your browser.';
  const action = status.requiresReauth ? 'Sign in again' : 'Sign in';
  return (
    <>
      {status.requiresReauth && 'Session expired. '}
      <button
        type="button"
        aria-label={`${action} to ${label}`}
        disabled={busy || phase !== null}
        onClick={() => void act('begin')}
      >
        {action}
      </button>
      {error && <span role="alert"> Couldn’t start sign-in. Try again.</span>}
    </>
  );
}

/** `ModelSharingAsk` with the preset its provider came from, read only while it shows. */
function SharingAsk({
  config,
  provider,
  ...props
}: Omit<Parameters<typeof ModelSharingAsk>[0], 'preset'> & { config: Config; provider?: string }) {
  const presets = usePresets(report);
  const preset = config.providers.find((entry) => entry.id === provider)?.preset;
  return <ModelSharingAsk {...props} preset={presets?.find((entry) => entry.id === preset)} />;
}

/** The most rows a search shows in the composer's model list, which never scrolls. */
const QUICK_ROWS = 8;

/**
 * The offer the composer's chip shows for a thread on `current`: the first a sign-in of this
 * computer promotes that has not been seen. None for a thread on a linked host, whose sign-ins
 * are its own, nor once the thread uses any model in the offer.
 */
export function composerOffer(
  config: Config,
  current: string,
  linked: boolean,
  offers: readonly SharingOffer[] | undefined,
  seen: readonly string[],
) {
  if (linked) return undefined;
  for (const provider of config.providers) {
    const account = provider.credential?.startsWith('session:')
      ? provider.credential.slice('session:'.length)
      : undefined;
    const offer = offers?.find((entry) => entry.account === account && entry.offered);
    const promotion = offer?.promotion;
    if (!offer || !promotion || !promotion.models[0] || seen.includes(promotion.title)) continue;
    if (
      signInOf(config, current) === account &&
      promotion.models.includes(current.slice(current.indexOf('/') + 1))
    )
      return undefined;
    return { provider, offer, promotion };
  }
  return undefined;
}

/** Whether the composer's offer chip shows, which the invite chip gives its place to. */
export function useComposerOfferShown(config: Config, current: string, linked: boolean): boolean {
  return !!composerOffer(config, current, linked, useSharingOffers(), useOffersSeen());
}

/**
 * The offer a sign-in of this computer promotes, as a chip at the top of the
 * composer: it opens the composer's model list, where the offer's models stand
 * in a section of their own. It shows until clicked or a model menu first
 * shows the offer's models, and again for a new offer (`composerOffer`).
 */
export function OfferChip({
  config,
  current,
  linked,
  open,
}: {
  config: Config;
  current: string;
  linked: boolean;
  open(): void;
}) {
  const shown = composerOffer(config, current, linked, useSharingOffers(), useOffersSeen());
  if (!shown) return null;
  const { provider, offer, promotion } = shown;
  return (
    <span className="composer-offer">
      <OfferPill
        preset={provider.preset}
        offer={offer}
        use={() => {
          seeOffers([promotion.title]);
          open();
        }}
      />
    </span>
  );
}

/** `ModelOfferPill` with its provider's preset, read only while it shows. */
function OfferPill({
  preset,
  ...props
}: Omit<Parameters<typeof ModelOfferPill>[0], 'preset' | 'picked'> & { preset?: string }) {
  const presets = usePresets(report);
  return (
    <ModelOfferPill
      {...props}
      picked={false}
      preset={presets?.find((entry) => entry.id === preset)}
    />
  );
}

type Row = ModelRow;

function servedId({ model }: Row) {
  return model.model ?? model.id.slice(model.id.indexOf('/') + 1);
}

/**
 * How a model choice goes, for `Palette`'s `choose`. A thread being created
 * takes its model once its host has it: `choose` calls `waiting` before it
 * waits, which leaves the palette closable, ending the wait (`signal`, the
 * palette's own); and `sent` once it hands the choice to the host, which
 * the palette then waits for.
 */
export interface ModelChoice {
  signal: AbortSignal;
  waiting(): void;
  sent(): void;
}

export function Palette({
  config,
  host,
  hostName,
  current: threadModel,
  currentEffort: threadEffort,
  currentWindow: threadWindow,
  recent,
  anchor,
  used = [],
  onPreviewEffort,
  select,
  choose,
  close,
  openProviders,
  addProvider,
}: {
  config: Config;
  /**
   * The linked host that runs the thread, by id: its models are offered,
   * not this computer's. None for a thread on this computer.
   */
  host?: string;
  /** What to call that host. */
  hostName?: string;
  current: string;
  currentEffort: string;
  currentWindow: number | null;
  recent: string[];
  anchor?: DOMRect;
  /** The models of the host's threads, most recently used first. */
  used?: string[];
  /**
   * Shows the effort a drag of the composer's slider is over; none once it ends. `chosen`
   * keeps the level released on until the thread has it, and with no level gives it up.
   */
  onPreviewEffort?(level?: string, chosen?: boolean): void;
  /** The model highlighted as it opens, if not the current one. */
  select?: string;
  choose(
    model: string,
    effort: string,
    contextWindow: number | null,
    choice: ModelChoice,
  ): Promise<void> | void;
  close(): void;
  /** Opens Settings on its providers, where the user adds one of their own. */
  openProviders?(): void;
  /** Opens the Add provider sheet directly from the model picker. */
  addProvider?(): void;
}) {
  // A save can finish before the updated thread arrives. Keep subsequent choices on
  // the acknowledged model, including its default (null) context window.
  const [saved, setSaved] = useState<{ model: string; effort: string; window: number | null }>();
  if (
    saved &&
    saved.model === threadModel &&
    saved.effort === threadEffort &&
    saved.window === threadWindow
  )
    setSaved(undefined);
  const current = saved?.model ?? threadModel;
  const currentEffort = saved?.effort ?? threadEffort;
  const currentWindow = saved ? saved.window : threadWindow;
  const [full, setFull] = useState(false);
  // The composer's list marks the current model with a check; a row is highlighted only once
  // the keyboard or a search moves to one.
  const [navigated, setNavigated] = useState(false);
  const [openGroups, setOpenGroups] = useState<Set<string>>(() => new Set());
  const [favorites, setFavorites] = useState(favoriteModels);
  const [chosen] = useState(recentModelChoices);
  // The composer's list stays open after a choice, in the order it opened in: the rows do not
  // move under the pointer as the thread takes the model chosen.
  const [{ current: openedOn, used: usedAtOpen }] = useState({ current, used });
  const [query, setQuery] = useState('');
  const [choice, setChoice] = useState({ id: select ?? current, asTyped: false });
  const [effort, setEffort] = useState(currentEffort || config.defaultEffort);
  const [previewEffort, setPreviewEffort] = useState<string>();
  const [chosenWindow, setChosenWindow] = useState(currentWindow || null);
  const [windowModel, setWindowModel] = useState(current);
  /**
   * `waiting` for the thread's host, when the palette can still be closed;
   * `saving` once the choice is on its way, when it cannot.
   */
  const [phase, setPhase] = useState<'idle' | 'waiting' | 'saving'>('idle');
  const saving = phase === 'saving';
  const busy = phase !== 'idle';
  const sending = useRef(false);
  const applying = useRef(false);
  const activeRow = useRef<HTMLLIElement>(null);
  const [error, setError] = useState('');
  /** The data sharing check the user gave in the menu, and whether its words changed. */
  const [consent, setConsent] = useState<SharingConsent | null>(null);
  const [sharingChanged, setSharingChanged] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const modelButton = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  /** The keys went elsewhere while a choice was saving: the composer's list closes once it has. */
  const leaving = useRef(false);
  // Closing to open Settings hands focus to Settings rather than the composer behind it.
  const restoreComposer = useRef(true);
  useEffect(() => {
    const prompt = focusedComposer();
    const value = prompt?.value;
    const selection =
      prompt && ([prompt.selectionStart, prompt.selectionEnd, prompt.selectionDirection] as const);
    return () => {
      if (!restoreComposer.current) return;
      const current = focusedComposer();
      current?.focus({ preventScroll: true });
      if (current && current === prompt && current.value === value && selection)
        current.setSelectionRange(...selection);
    };
  }, []);
  /** Owns the wait of a choice for a thread being created: closing the palette ends it. */
  const waits = useWaitOwner();
  const { list, refreshing, loading, error: loadError, refetch } = useModelCatalog(config, host);
  const onAddProvider = addProvider ?? openProviders;
  // No model to choose, as far as the list can say: offer the user's own provider.
  const emptyList = !host && offersNoModels(list) && !refreshing && !loading?.length;
  const offerOwn = emptyList && !!onAddProvider && !query;
  // The host's own word on the thread's model: a provider may run one it does not list.
  const canAsk = useContext(DaemonCapabilities).includes('model_availability');
  const ownAvailability = useModelAvailability(config, current, canAsk && emptyList, host);
  const canRefetch = useContext(DaemonCapabilities).includes('refresh_models');
  // A linked host's groups list in its own providers' order.
  const order = useMemo(
    () =>
      host ? (list ? hostProviders(list) : []) : config.providers.map((provider) => provider.id),
    [host, list, config.providers],
  );
  const offers = useSharingOffers();
  // When a local sign-in's offer names promoted models that the catalog fetch
  // refused (e.g. `sharing_required`) or omitted, include them from the offer
  // itself so the promotion and its consent control stay reachable, without
  // duplicating models already present in the catalog.
  const catalogModels = useMemo((): ModelOption[] => {
    const listed = list?.models ?? [];
    if (host || !offers?.length) return listed;
    const missing: ModelOption[] = [];
    const added = new Set<string>();
    for (const offer of offers) {
      const promotion = offer.offered ? offer.promotion : undefined;
      if (!promotion?.models.length) continue;
      const lead = config.providers.find(
        (entry) => entry.credential === `session:${offer.account}`,
      );
      if (!lead) continue;
      const name = lead.name || offer.name || lead.id;
      for (const served of promotion.models) {
        if (!served.trim()) continue;
        const alreadyListed = listed.some(
          (entry) =>
            signInOf(config, entry.id, entry.provider) === offer.account &&
            (entry.model ?? entry.id.slice(entry.id.indexOf('/') + 1)) === served,
        );
        const id = `${lead.id}/${served}`;
        if (alreadyListed || added.has(id)) continue;
        added.add(id);
        missing.push({
          id,
          model: served,
          provider: lead.id,
          providerName: name,
          group: lead.id,
          groupName: name,
          api: lead.api,
        });
      }
    }
    return missing.length ? [...listed, ...missing] : listed;
  }, [list, host, offers, config]);
  // A promotion can end while the menu is open.
  const now = useOfferTime(catalogModels);
  /** What to show of each model's own offer, by id. */
  const offerViews = useMemo(
    () => new Map(catalogModels.map((model) => [model.id, offerView(model.offer, now)])),
    [catalogModels, now],
  );
  const effectiveList = useMemo((): ModelList | undefined => {
    if (list) return catalogModels === list.models ? list : { ...list, models: catalogModels };
    return catalogModels.length ? { models: catalogModels, errors: [] } : undefined;
  }, [list, catalogModels]);
  const hideCurrent =
    emptyList &&
    !!onAddProvider &&
    catalogModels.length === 0 &&
    (!current ||
      ownAvailability?.available === false ||
      (!!list?.unavailable?.length && ownAvailability?.available !== true));
  const quick = anchor && !full;
  /** Where the window's title bar ends, as the list opens: the list stays below it. */
  const [titleBar] = useState(() =>
    anchor ? (document.querySelector('.title-bar')?.getBoundingClientRect().bottom ?? 0) : 0,
  );
  const emptyPopover = quick && hideCurrent;
  /**
   * The promotion a row's model is under, which the menu marks: the account
   * its provider signs in with is offered sharing, and the offer names the
   * model. The menu marks it free, under the offer's own label: it is used
   * only with the sharing on, which choosing it asks for.
   */
  const promotionOf = (row: Row) => {
    if (host) return undefined;
    const account = signInOf(config, row.model.id, row.model.provider);
    const id = servedId(row);
    return offers?.find(
      (entry) =>
        entry.account === account && entry.offered && !!entry.promotion?.models.includes(id),
    )?.promotion;
  };
  const promoted = (row: Row) => !!promotionOf(row);
  // The models an offer is for lead the menu, under their own heading,
  // until the user searches: each once, out of the groups below.
  const older = useMemo(() => {
    const ids = olderModels(catalogModels);
    for (const id of [current, config.defaultModel, select, ...favorites]) if (id) ids.delete(id);
    return ids;
  }, [catalogModels, current, config.defaultModel, select, favorites]);
  const ranked = useMemo((): Row[] => {
    const all = rankModels(
      catalogModels,
      query,
      recent.filter((id) => !older.has(id)),
      favorites,
      order,
    );
    if (query) return all;
    const seen = new Set<string>();
    // Keep each offer together, in the same order as its sign-in card and Try it chip.
    const groups = new Map<SharingPromotion, Row[]>();
    for (const row of all) {
      const promotion = promotionOf(row);
      if (!promotion || seen.has(row.model.id)) continue;
      seen.add(row.model.id);
      const group = groups.get(promotion) ?? [];
      group.push(row);
      groups.set(promotion, group);
    }
    const free = [...groups].flatMap(([promotion, rows], index) => {
      const position = (row: Row) => promotion.models.indexOf(servedId(row));
      return rows
        .sort((a, b) => position(a) - position(b))
        .map((row) => ({ ...row, group: promotion.label, section: `promotion:${index}` }));
    });
    return [...free, ...all.filter((row) => !seen.has(row.model.id))];
    // `promotionOf` reads the offers and the configuration, listed here.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [catalogModels, query, recent, favorites, order, offers, config, host, older]);
  const olderCounts = new Map<string, number>();
  if (!query)
    for (const row of ranked) {
      if (older.has(row.model.id) && row.section.startsWith('provider:'))
        olderCounts.set(row.section, (olderCounts.get(row.section) ?? 0) + 1);
    }
  const visible = ranked.filter(
    (row) =>
      !(hideCurrent && row.model.id === current) &&
      (!olderCounts.has(row.section) ||
        openGroups.has(row.section) ||
        !older.has(row.model.id) ||
        choice.id === row.model.id),
  );
  const collapsed = [...olderCounts.keys()].filter(
    (section) => !visible.some((row) => row.section === section),
  );
  const typed = query.trim();
  // A pasted ID can match the name a provider serves, not just its full
  // reference. Keep the catalog settings even if the user clicked it before
  // discovery finished. Leave nicknames to the host.
  const providers = windowProviders(config, host, list);
  const exact = useMemo(
    () => (typed ? exactReference(ranked, typed, providers, effectiveList) : undefined),
    [ranked, typed, providers, effectiveList],
  );
  const exactId = exact?.id;
  const quickRows = useMemo(() => {
    if (!quick) return ranked;
    // The thread's own model, then the models chosen in this picker, then the other threads'.
    const history = [...new Set([openedOn, ...chosen, ...usedAtOpen])].filter(Boolean);
    // A thread may name its model without its provider.
    const recency = (row: Row) => {
      const index = history.findIndex((id) => id === row.model.id || id === servedId(row));
      return index < 0 ? history.length : index;
    };
    const inFree = ({ model, section }: Row) =>
      isFreeModel(model.offer, section.startsWith('promotion:'), now);
    const listed = new Set(catalogModels.map((model) => model.id));
    const matches = ranked.filter(
      (row) =>
        listed.has(row.model.id) &&
        (query ||
          row.section.startsWith('promotion:') ||
          inFree(row) ||
          recency(row) < history.length ||
          !older.has(row.model.id)),
    );
    const plain = (row: Row): Row => ({
      ...row,
      group: '',
      section: '',
      source: row.source ?? row.model.providerName ?? row.model.provider,
    });
    // The list never scrolls: a search shows its best matches, and **All** has the rest.
    if (query) {
      // Matching favorites can outrank the exact model that Enter selects.
      const index = exactId ? matches.findIndex((row) => row.model.id === exactId) : -1;
      if (index >= QUICK_ROWS) matches[QUICK_ROWS - 1] = matches[index];
      return matches.slice(0, QUICK_ROWS).map(plain);
    }
    // The models an offer is for stay, in a section of their own, however long ago they were
    // used; `ranked` has already put them first and in the offer's order.
    const offered: Row[] = [];
    const rest: Row[] = [];
    for (const row of matches) {
      if (inFree(row)) offered.push(row);
      else rest.push(row);
    }
    // Of the rest, the models used last lead; with none, or too few, the latest of each
    // provider follow.
    rest.sort((a, b) => recency(a) - recency(b));
    // Five of them, or four under an offer's models, so the list stays short.
    const room = offered.length ? 4 : 5;
    // A model chosen by searching takes the last place, so its check shows.
    const active = rest.findIndex((row) => row.model.id === current);
    if (active >= room) rest[room - 1] = rest[active];
    // With no offer, the list is one and needs no headings.
    if (!offered.length) return rest.slice(0, room).map(plain);
    return [
      ...offered.map((row) => ({ ...plain(row), group: 'Free', section: 'free' })),
      ...rest.slice(0, room).map((row) => ({ ...plain(row), group: 'Recent', section: 'recent' })),
    ];
  }, [
    quick,
    ranked,
    openedOn,
    usedAtOpen,
    chosen,
    catalogModels,
    query,
    exactId,
    older,
    current,
    now,
  ]);
  const rowName = (row: Row) =>
    modelName(row.model.model && row.bare ? row.model.model : row.model.id);
  const sharedNames = new Set<string>();
  if (quick) {
    const seen = new Set<string>();
    for (const row of quickRows) {
      const name = rowName(row);
      if (seen.has(name)) sharedNames.add(name);
      seen.add(name);
    }
  }
  const custom = (exact && !exact.keepTyped) || (hideCurrent && typed === current) ? '' : typed;
  // Keep a choice made against a loaded catalog, even a cached one.
  // Favorites can appear before the host has listed any alternatives.
  const setSelected = (id: string) => setChoice({ id, asTyped: !!list && id === custom });
  const useExact = !choice.id || (choice.id === typed && (!custom || !choice.asTyped));
  const selection = exact && useExact ? exact.id : choice.id;
  const rows: Row[] = quick
    ? quickRows
    : custom
      ? [...visible, { model: { id: custom }, group: '', section: '' }]
      : visible;
  // Dismiss an offer's composer chip only once a promoted row for it has
  // actually been shown in this menu.
  const shownOfferTitles = useMemo(() => {
    if (host) return [];
    const titles = new Set<string>();
    for (const row of quick ? quickRows : ranked) {
      const promotion = promotionOf(row);
      if (promotion) titles.add(promotion.title);
    }
    return [...titles];
    // `promotionOf` reads the offers and the configuration, listed here.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [quick, quickRows, ranked, host, config, offers]);
  useEffect(() => {
    if (shownOfferTitles.length > 0) seeOffers(shownOfferTitles);
  }, [shownOfferTitles]);
  // Keep custom current and pending models available even after unfavoriting. With no
  // model listed and the thread's own one that no provider serves, that one alone goes: a
  // favorite or a pending choice a provider may run unlisted stays.
  for (const id of quick ? [] : [current, selection]) {
    if (hideCurrent && id === current) continue;
    if (id && (!query || id === selection) && !rows.some((row) => row.model.id === id))
      rows.splice(favorites.length, 0, {
        model: { id },
        group: query ? '' : 'recent',
        section: query ? '' : 'recent',
      });
  }
  /** Why the thread's host cannot run a row's model, when it is sure it cannot. */
  const unserved = (id: string) =>
    host ? unservedOn(config, list, hostName ?? host, id) : undefined;
  const cursor = Math.max(
    0,
    rows.findIndex((row) => row.model.id === selection),
  );
  const highlighted = rows[cursor]?.model.id;
  const blocked = highlighted ? unserved(highlighted) : undefined;
  const offerDetails = highlighted && offerViews.get(highlighted)?.details;
  // A model whose provider signs in with an account that is offered data
  // sharing it has not turned on is asked for it here, before it is chosen:
  // the provider serves it only while the account shares. Only this
  // computer's sign-ins are known; a linked host's are its own.
  const highlightedProvider = rows[cursor]?.model.provider;
  const askedOf =
    !host && highlighted ? signInOf(config, highlighted, highlightedProvider) : undefined;
  const offered = useSharingToAsk(askedOf);
  // Only the models the sharing is for ask: the id the provider serves, as
  // the row lists it, or the reference's part after its provider.
  const served = rows[cursor] && servedId(rows[cursor]);
  const sharing =
    offered?.promotion && served && offered.promotion.models.includes(served) ? offered : undefined;
  // The model is free while the account shares, and offered no other way:
  // it is chosen only once the box is checked.
  const sharingChecked = !!sharing && consentFor(consent, sharing);
  const needsSharing = !!sharing && !sharingChecked;
  /** The next row from the cursor, `step` at a time, whose model the host can run. */
  const step = (by: 1 | -1) => {
    for (let index = cursor + by; index >= 0 && index < rows.length; index += by)
      if (!unserved(rows[index].model.id)) return rows[index].model.id;
    return rows[cursor]?.model.id ?? '';
  };
  const effortModel = quick ? current : (highlighted ?? current);
  const efforts = modelEfforts(effortModel, host);
  const selectedEffort = modelEffort(effortModel, effort, host);
  const option = rows[cursor]?.model;
  const windows = windowChoices(config, highlighted ?? current, providers, list);
  /** The window the model runs with when none is chosen. */
  const defaultWindow = windows[0];
  // Before the host learned a model's default, it accepted the fallback
  // tiers. Keep the thread's saved tier available for effort-only edits.
  const savedWindow =
    highlighted === current &&
    option?.defaultContextWindow &&
    currentWindow &&
    fallbackWindows.includes(currentWindow)
      ? currentWindow
      : null;
  const selectedWindow =
    savedWindow && chosenWindow === savedWindow
      ? savedWindow
      : retainedWindow(config, highlighted ?? current, providers, list, chosenWindow);
  if (!quick && windowModel !== (highlighted ?? current)) {
    setWindowModel(highlighted ?? current);
    setChosenWindow(selectedWindow);
  }
  useEffect(() => {
    // Again once a choice is saved: the search was disabled meanwhile, and gave up the keys.
    if (phase === 'idle' && !leaving.current)
      (emptyPopover ? modelButton : input).current?.focus({ preventScroll: true });
  }, [full, emptyPopover, phase]);
  useEffect(() => {
    onPreviewEffort?.(previewEffort);
    return () => onPreviewEffort?.();
  }, [previewEffort, onPreviewEffort]);
  // The composer's list is a menu: it closes when the window gives up the keys, as to the
  // menu bar or another app, as well as on a press outside it.
  useEffect(() => {
    if (!quick) return;
    // Only once the window has really given the keys up: a blur that the window answers with
    // its focus at once, as around a menu bar's menu, closes nothing.
    const away = () => {
      setTimeout(() => {
        if (document.hasFocus()) return;
        // A choice on its way finishes first: the list closes behind it.
        if (sending.current) leaving.current = true;
        else close();
      });
    };
    // Another dialog took the keys, as Settings opened from the menu bar does: the list closes
    // under it, and leaves the keys where they went. Focus that only returns to the thread,
    // as the composer takes it back, closes nothing: a press outside the list already does.
    const moved = (event: FocusEvent) => {
      if (!(event.target instanceof Element)) return;
      if (panel.current?.contains(event.target)) return;
      if (!event.target.closest('[role="dialog"], dialog, .modal-backdrop')) return;
      restoreComposer.current = false;
      // A choice on its way finishes first; the list then closes, and never takes the keys back.
      if (sending.current) leaving.current = true;
      else close();
    };
    window.addEventListener('blur', away);
    document.addEventListener('focusin', moved);
    return () => {
      window.removeEventListener('blur', away);
      document.removeEventListener('focusin', moved);
    };
  }, [quick, close]);
  useEffect(() => {
    const row = activeRow.current;
    row?.scrollIntoView({ block: 'nearest' });
    // Up and down only: the list never scrolls sideways.
    const list = row?.closest('ul');
    if (list?.scrollLeft) list.scrollLeft = 0;
  }, [highlighted, full]);
  const toggleOlder = (section: string, group: string) => {
    const open = openGroups.has(section);
    return (
      <button
        type="button"
        className="older-models"
        aria-expanded={open}
        aria-label={group ? `${group}: older models` : 'Older models'}
        disabled={busy}
        onClick={() => {
          const next = new Set(openGroups);
          if (open) {
            next.delete(section);
            if (rows[cursor]?.section === section && older.has(choice.id)) setSelected(current);
          } else next.add(section);
          setOpenGroups(next);
        }}
      >
        {open ? 'Hide older models' : `Older models (${olderCounts.get(section)})`}
      </button>
    );
  };
  const dismiss = () => {
    if (!sending.current) close();
  };
  const apply = async (target = rows[cursor], level = effort) => {
    if (!target || unserved(target.model.id) || applying.current || busy) return;
    const id = target.model.id;
    if (quick) {
      setSelected(id);
      const provider = signInOf(config, id, target.model.provider);
      if (
        !host &&
        provider &&
        (!offers ||
          offers.some(
            (o) =>
              o.account === provider &&
              o.offered &&
              !o.enabled &&
              o.promotion?.models.includes(servedId(target)),
          ))
      ) {
        setEffort(level);
        setFull(true);
        return;
      }
    } else if (needsSharing) return;
    // The palette's own: closing it ends a wait for the thread's host, and
    // nothing of this choice touches a palette opened after.
    const signal = waits();
    applying.current = true;
    sending.current = true;
    setPhase('saving');
    setError('');
    try {
      if (!quick && sharing && sharingChecked && (await turnOnSharing(sharing))) {
        setPhase('idle');
        return;
      }
      const nextEffort = quick ? modelEffort(id, level, host) : selectedEffort;
      const nextWindow = quick
        ? id === current
          ? currentWindow
          : retainedWindow(config, id, providers, list, currentWindow)
        : selectedWindow;
      await choose(id, nextEffort, nextWindow, {
        signal,
        waiting: () => {
          if (signal.aborted) return;
          sending.current = false;
          setPhase('waiting');
        },
        sent: () => {
          if (signal.aborted) return;
          sending.current = true;
          setPhase('saving');
        },
      });
      // The model left stays in the list too: a thread keeps only the one it runs now.
      if (id !== current) rememberModelChoices(id, current);
      if (signal.aborted) return;
      // The composer's list stays open: the effort can follow a model, or a model an effort.
      if (quick && leaving.current) return;
      if (quick) {
        setSaved({ model: id, effort: nextEffort, window: nextWindow });
        setChosenWindow(nextWindow);
        setWindowModel(id);
        setEffort(nextEffort);
        setQuery('');
        setSelected(id);
        setNavigated(false);
      } else close();
    } catch (error) {
      onPreviewEffort?.(undefined, true);
      // The composer's slider goes back to the effort the thread still has.
      if (quick) setEffort(currentEffort || config.defaultEffort);
      // Closed while it waited for the thread's host: nothing to say.
      if (signal.aborted || cancelled(error)) return;
      if (error instanceof SharingNotSaved) {
        void report(error.cause);
        setError(NOT_SAVED);
        return;
      }
      setError(`Could not apply model selection: ${String(error)}`);
    } finally {
      applying.current = false;
      sending.current = false;
      // The keys went elsewhere while it saved: saved or not, the composer's list closes now.
      if (!signal.aborted && quick && leaving.current) close();
      else if (!signal.aborted) setPhase('idle');
    }
  };
  /**
   * Turns `offer`'s data sharing on, as checked: whether its words changed
   * meanwhile, in which case the check is cleared to give again.
   */
  const turnOnSharing = async (offer: SharingOffer) => {
    let changed: boolean;
    try {
      changed = await setSharing(offer, true);
    } catch (error) {
      throw new SharingNotSaved(error);
    }
    setSharingChanged(changed);
    if (changed) setConsent(null);
    return changed;
  };
  const currentModel = quick ? catalogModels.find((option) => option.id === current) : undefined;
  const openProviderSetup = () => {
    if (sending.current || !onAddProvider) return;
    restoreComposer.current = false;
    close();
    onAddProvider();
  };
  const width = 320;
  // The composer's list stands over the composer, 8px clear of it and of the title bar. Where
  // that leaves it too little height, it comes down over the composer, never up over the title bar.
  const top = titleBar + 8;
  const foot = Math.max((anchor?.top ?? 0) - 8, top + 164);
  return (
    <div
      className={quick ? 'palette-backdrop quick-model-backdrop' : 'palette-backdrop'}
      data-tauri-drag-region="deep"
      onClick={dismiss}
      // The composer's list closes as a press lands outside it, title bar included, where the
      // window takes the press for a drag and no click follows.
      onMouseDown={
        quick
          ? (e) => {
              if (e.button === 0 && e.target === e.currentTarget) dismiss();
            }
          : undefined
      }
    >
      <div
        ref={panel}
        className={quick ? 'palette quick-model' : 'palette model-palette'}
        style={
          quick
            ? {
                width: `min(${width}px, 100vw - 16px)`,
                left: `clamp(8px, ${anchor.left}px, 100vw - ${width + 8}px)`,
                bottom: `max(8px, 100vh - ${foot}px)`,
                maxHeight: `min(100vh - ${top + 8}px, ${foot - top}px)`,
              }
            : undefined
        }
        data-tauri-drag-region="false"
        role="dialog"
        aria-modal="true"
        aria-label="Choose model"
        aria-busy={busy}
        onClick={(e) => e.stopPropagation()}
        // A press on the composer's list, off its controls, leaves the keys in its search.
        onMouseDown={
          quick
            ? (e) => {
                if (!(e.target as HTMLElement).closest('input, button')) e.preventDefault();
              }
            : undefined
        }
        onKeyDown={(e) => {
          if (escapeKey(e.nativeEvent)) {
            e.preventDefault();
            e.stopPropagation();
            dismiss();
          }
        }}
      >
        {emptyPopover && (
          <button
            ref={modelButton}
            type="button"
            className="quick-add-provider"
            disabled={busy}
            onClick={openProviderSetup}
          >
            No models available
            <span>
              Add provider <span aria-hidden="true">›</span>
            </span>
          </button>
        )}
        {!emptyPopover && (
          <div className="model-choices">
            <div className="palette-search">
              <input
                ref={input}
                aria-label="Model search"
                placeholder="Search models…"
                role="combobox"
                aria-expanded="true"
                aria-controls="model-options"
                aria-activedescendant={highlighted ? `model-option-${cursor}` : undefined}
                // The composer's list stays open while a choice saves, and keeps the keys.
                disabled={busy && !quick}
                readOnly={busy}
                value={query}
                onChange={(e) => {
                  setQuery(e.target.value);
                  setSelected('');
                }}
                onKeyDown={(e) => {
                  if (e.key === 'ArrowDown') {
                    e.preventDefault();
                    setNavigated(true);
                    setSelected(step(1));
                  } else if (e.key === 'ArrowUp') {
                    e.preventDefault();
                    setNavigated(true);
                    setSelected(step(-1));
                  } else if (e.key === 'Enter' && !imeKey(e.nativeEvent)) {
                    e.preventDefault();
                    void apply();
                  }
                }}
              />
              {quick && (
                <button
                  className="quick-all"
                  aria-label="All models"
                  type="button"
                  // Never dimmed while a choice saves: the list stays open, and it would flash.
                  onClick={() => {
                    if (!query.trim()) setSelected(current);
                    setChosenWindow(currentWindow);
                    setWindowModel(current);
                    setEffort(currentEffort || config.defaultEffort);
                    setFull(true);
                  }}
                >
                  All
                  <svg
                    aria-hidden="true"
                    className="chevron"
                    width="12"
                    height="12"
                    viewBox="0 0 12 12"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.4"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <path d="m4.5 3 3 3-3 3" />
                  </svg>
                </button>
              )}
              {/* In the full picker the same corner adds a provider, as it lists all models in
                  the composer's. */}
              {!quick && !host && !offerOwn && onAddProvider && (
                <button
                  className="quick-all palette-add-provider"
                  type="button"
                  disabled={saving}
                  onClick={openProviderSetup}
                >
                  Add providers
                  <svg
                    aria-hidden="true"
                    className="chevron"
                    width="12"
                    height="12"
                    viewBox="0 0 12 12"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.4"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  >
                    <path d="m4.5 3 3 3-3 3" />
                  </svg>
                </button>
              )}
            </div>
            {/* More providers can be added: said over the composer's models until dismissed or
                used, on this computer, whose providers "Add provider" adds to. */}
            {quick && !host && onAddProvider && !query && (
              <ProviderPromo config={config} disabled={busy} add={openProviderSetup} />
            )}
            {/* The models scroll on the left; the chosen model's settings and the offer stay on the right. */}
            <div className="palette-body">
              <div className="palette-list">
                <ul id="model-options" role="listbox" aria-label="Models">
                  {rows.map((row, index) => {
                    const { model, group, section, bare } = row;
                    // The composer's list names a provider only to tell two rows apart.
                    const source = quick && !sharedNames.has(rowName(row)) ? undefined : row.source;
                    const reason = unserved(model.id);
                    const offer = offerViews.get(model.id);
                    // A model with an offer of its own goes by that alone, though it ended or
                    // may have changed, over the sharing offer that also names it.
                    const badge =
                      model.offer !== undefined ? offer?.badge : promoted(row) ? 'Free' : undefined;
                    const from =
                      source ??
                      (query && !quick
                        ? (model.providerName ?? model.provider ?? model.api)
                        : undefined);
                    const note =
                      reason ??
                      (model.id === custom
                        ? 'use as typed'
                        : [from, offer?.note].filter(Boolean).join(' · '));
                    return (
                      <Fragment key={model.id}>
                        {(group || olderCounts.has(section)) &&
                          section !== rows[index - 1]?.section && (
                            <li className="palette-group" role="presentation">
                              {group}
                              {olderCounts.has(section) && toggleOlder(section, group)}
                            </li>
                          )}
                        <li
                          role="option"
                          aria-selected={index === cursor}
                          aria-current={quick && model.id === current ? true : undefined}
                          aria-disabled={reason ? true : undefined}
                          title={reason ?? (offer?.details || undefined)}
                          className={`${index === cursor && (!quick || navigated || query) ? 'active' : ''} ${model.id === current ? 'current' : ''} ${reason ? 'unserved' : ''} ${badge || offer?.note ? 'promoted' : ''}`}
                          id={`model-option-${index}`}
                          ref={index === cursor ? activeRow : undefined}
                          onClick={() => {
                            if (busy) return;
                            // A model the thread's host cannot run is shown, never chosen.
                            if (quick) void apply(row);
                            else if (!reason) setSelected(model.id);
                            input.current?.focus({ preventScroll: true });
                          }}
                        >
                          {/* Under its group's heading, or beside its group's name, a model shows
                    the id its provider serves. */}
                          <strong title={model.id}>
                            {modelName(model.model && bare ? model.model : model.id)}
                          </strong>
                          {/* The thread's own model joins the note beside it with a dot; with no
                    note, a dot alone would read as one left out. */}
                          {!quick && model.id === current && !badge && note && (
                            <span className="model-dot" aria-hidden="true">
                              ·
                            </span>
                          )}
                          {badge && <span className="model-free">{badge}</span>}
                          {note && (
                            <small className={reason ? 'model-unserved' : undefined}>{note}</small>
                          )}
                          {quick && model.id === current && (
                            <svg
                              className="quick-check"
                              aria-hidden="true"
                              width="14"
                              height="14"
                              viewBox="0 0 14 14"
                              fill="none"
                              stroke="currentColor"
                              strokeWidth="1.6"
                              strokeLinecap="round"
                              strokeLinejoin="round"
                            >
                              <path d="m3 7.5 2.8 2.8L11 4.5" />
                            </svg>
                          )}
                          {!quick && (
                            <button
                              type="button"
                              className="model-favorite"
                              aria-label={`Favorite ${model.id}`}
                              aria-pressed={favorites.includes(model.id)}
                              title={
                                model.id === custom
                                  ? 'Apply this model before adding it to favorites'
                                  : favorites.includes(model.id)
                                    ? 'Remove from favorites'
                                    : 'Add to favorites'
                              }
                              disabled={busy || model.id === custom}
                              onClick={(event) => {
                                event.stopPropagation();
                                try {
                                  const next = toggleFavoriteModel(model.id);
                                  setSelected(highlighted ?? current);
                                  setFavorites(next);
                                  setError('');
                                } catch (error) {
                                  setError(`Could not save favorites: ${String(error)}`);
                                }
                              }}
                            >
                              <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
                                <path d="m12 3 2.8 5.7 6.3.9-4.55 4.45 1.07 6.28L12 17.36l-5.62 2.97 1.07-6.28L2.9 9.6l6.3-.9Z" />
                              </svg>
                            </button>
                          )}
                        </li>
                      </Fragment>
                    );
                  })}
                  {!quick &&
                    collapsed.map((section) => {
                      const group = ranked.find((row) => row.section === section)!.group;
                      return (
                        <li className="palette-group" key={section} role="presentation">
                          {group}
                          {toggleOlder(section, group)}
                        </li>
                      );
                    })}
                  {/* No provider of this computer lists a model: say so, and offer the user's own
                  provider in place of a list that has nothing to choose. */}
                  {offerOwn ? (
                    <li className="palette-connect" role="presentation">
                      <strong>No models available</strong>
                      <p>Connect a provider you already use, with its API key or sign-in.</p>
                      <button type="button" disabled={saving} onClick={openProviderSetup}>
                        Connect your own provider
                      </button>
                    </li>
                  ) : (
                    list &&
                    rows.length === 0 && (
                      <li className="empty">
                        {refreshing ? 'Loading models…' : 'No model matches.'}
                      </li>
                    )
                  )}
                </ul>
              </div>
              {!quick && (
                <div className="palette-side">
                  {/* With no model to choose, nothing to say of one; with none highlighted, only that. */}
                  {!(hideCurrent && !highlighted) && (
                    <div className="palette-footer">
                      <ModelHeading list={effectiveList} id={highlighted} />
                      {offerDetails && <small className="palette-offer">{offerDetails}</small>}
                      {(option?.images !== undefined || option?.tools !== undefined) && (
                        <small>
                          {[
                            option.images === undefined
                              ? null
                              : option.images
                                ? 'Image input'
                                : 'No image input',
                            option.tools === undefined
                              ? null
                              : option.tools
                                ? 'Tool calls'
                                : 'No tool calls',
                          ]
                            .filter(Boolean)
                            .join(' · ')}
                        </small>
                      )}
                      {highlighted && (
                        <>
                          <section className="palette-setting">
                            <div className="palette-setting-head">
                              <span>Reasoning effort</span>
                              {efforts.length > 0 && (
                                <span className="palette-setting-value">
                                  {effortLabel(selectedEffort)}
                                </span>
                              )}
                            </div>
                            {efforts.length === 0 ? (
                              <small>Set by the provider</small>
                            ) : (
                              <EffortSlider
                                levels={efforts}
                                value={selectedEffort}
                                disabled={busy}
                                choose={(level) => {
                                  setEffort(level);
                                }}
                              />
                            )}
                          </section>
                          <section className="palette-setting">
                            <div className="palette-setting-head">
                              <span>Context window</span>
                              <span className="palette-setting-value">
                                {windowLabel(selectedWindow ?? defaultWindow)}
                              </span>
                            </div>
                            {/* One pill per window; the model's own is its default, chosen as no choice. */}
                            <div
                              className="segmented pills"
                              role="radiogroup"
                              aria-label="Context window"
                            >
                              {(savedWindow && !windows.includes(savedWindow)
                                ? [...windows, savedWindow]
                                : windows
                              ).map((tokens) => {
                                const isDefault = tokens === defaultWindow;
                                const checked = isDefault
                                  ? selectedWindow === null || selectedWindow === tokens
                                  : selectedWindow === tokens;
                                return (
                                  <button
                                    key={tokens}
                                    type="button"
                                    role="radio"
                                    aria-checked={checked}
                                    className={checked ? 'active' : ''}
                                    disabled={busy}
                                    onClick={() => {
                                      if (isDefault) {
                                        setChosenWindow(null);
                                      } else {
                                        setChosenWindow(tokens);
                                      }
                                    }}
                                  >
                                    {isDefault
                                      ? `Default · ${windowLabel(tokens)}`
                                      : windowLabel(tokens)}
                                  </button>
                                );
                              })}
                            </div>
                          </section>
                        </>
                      )}
                    </div>
                  )}
                  {sharing && (
                    <SharingAsk
                      config={config}
                      provider={highlightedProvider ?? highlighted?.split('/')[0]}
                      offer={sharing}
                      checked={consentFor(consent, sharing)}
                      check={(checked) => {
                        setSharingChanged(false);
                        setConsent(
                          checked
                            ? {
                                account: sharing.account,
                                version: sharing.version,
                                signIn: sharing.signIn,
                              }
                            : null,
                        );
                      }}
                      changed={sharingChanged || (!!consent && !consentFor(consent, sharing))}
                      disabled={busy}
                    />
                  )}
                </div>
              )}
            </div>
            {quick ? (
              <>
                <small className="quick-status" role="status">
                  {phase === 'waiting'
                    ? 'Waiting for the new thread…'
                    : refreshing && !list
                      ? 'Loading models…'
                      : ''}
                </small>
                {current && efforts.length > 1 && (
                  <div className="quick-summary" title={current}>
                    <EffortSlider
                      levels={efforts}
                      value={previewEffort ?? selectedEffort}
                      // A drag while a choice saves previews nothing: its release is ignored.
                      preview={(level) => setPreviewEffort(busy ? undefined : level)}
                      // Not dimmed for the moment a choice saves: the list stays open, and a
                      // slider that fades and returns reads as redrawn. `apply` ignores a
                      // second choice meanwhile.
                      disabled={!!unserved(current)}
                      choose={(level) => {
                        if (level === selectedEffort || applying.current || busy) return;
                        // The slider and the composer keep the new level while it saves: the
                        // thumb does not fall back to the old one and move again.
                        setEffort(level);
                        onPreviewEffort?.(level, true);
                        void apply(
                          { model: currentModel ?? { id: current }, group: '', section: '' },
                          level,
                        );
                      }}
                    />
                  </div>
                )}
              </>
            ) : (
              <div className="palette-actions">
                <small className="palette-hint" role="status">
                  {refreshing
                    ? list
                      ? 'Refreshing models…'
                      : 'Loading models…'
                    : (blocked ??
                      (needsSharing ? 'Turn on data sharing to use this model for free' : ''))}
                </small>
                <button
                  type="button"
                  className="palette-refresh"
                  aria-label="Refresh models"
                  title={
                    canRefetch
                      ? 'Refresh models'
                      : 'Refresh models: this River Pilot daemon is too old to list models again; update it'
                  }
                  aria-busy={refreshing}
                  disabled={busy || refreshing || !canRefetch}
                  onClick={() => {
                    void refetch();
                  }}
                >
                  <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
                    <path
                      d="M13 8a5 5 0 1 1-1.46-3.54M13 2.5v3h-3"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.5"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                </button>
                <button type="button" disabled={saving} onClick={dismiss}>
                  Cancel
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={busy || !highlighted || !!blocked || needsSharing}
                  title={blocked ?? (needsSharing ? 'Turn on data sharing to continue' : undefined)}
                  onClick={() => {
                    void apply();
                  }}
                >
                  {saving ? 'Applying…' : busy ? 'Waiting for the new thread…' : 'Apply'}
                </button>
              </div>
            )}
          </div>
        )}
        {(error ||
          (!quick && (loadError || !!list?.errors.length || !!list?.unavailable?.length))) && (
          <ul className="palette-errors">
            {error && <li role="alert">{error}</li>}
            {loadError && <li role="alert">{loadError}</li>}
            {/* Each group that could not list says why, once; the others' models stay. */}
            {onePerGroup(list?.errors ?? [], (entry) => entry.endpoint).map((entry) => (
              <li key={entry.endpoint} role="alert">
                {groupName(entry, entry.endpoint)}: {entry.error}
              </li>
            ))}
            {/* A group whose sign-in has just completed says its models are on their way. */}
            {onePerGroup(list?.unavailable ?? [], (entry) => entry.provider).map((entry) => {
              const label = groupName(entry, entry.provider);
              const account = !host && signInOf(config, '', entry.provider);
              return (
                <li key={entry.provider} className="muted" role="status">
                  {label}:{' '}
                  {loading?.includes(entry.provider) ? (
                    'Loading models…'
                  ) : account ? (
                    <PaletteSignIn
                      key={account}
                      account={account}
                      label={label}
                      reason={entry.reason}
                      busy={busy}
                    />
                  ) : (
                    entry.reason
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </div>
  );
}

/** Turning data sharing on failed: the choice was not saved, and the model not chosen. */
class SharingNotSaved extends Error {
  constructor(cause: unknown) {
    super(NOT_SAVED, { cause });
  }
}

/**
 * The chosen model at the head of the menu's side: who serves it, small,
 * over its name, with who made it beside the provider where its id says.
 */
function ModelHeading({ list, id }: { list: ModelList | undefined; id: string | undefined }) {
  if (!id) return <strong className="palette-selection">Select a model</strong>;
  const { name, maker, provider } = modelParts(list, id);
  return (
    <div className="palette-selection" title={id}>
      {(provider || maker) && (
        <span className="palette-selection-from">
          {[provider, maker].filter(Boolean).join(' · ')}
        </span>
      )}
      <strong className="palette-selection-name">{modelName(name)}</strong>
    </div>
  );
}
