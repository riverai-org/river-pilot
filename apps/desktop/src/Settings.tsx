import {
  useContext,
  useDeferredValue,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { invoke } from '@tauri-apps/api/core';
import { act, backend } from './api';
import { copyText } from './clipboard';
import { suggestMyNextMessage } from './draftSuggestion';
import { DaemonCapabilities, useEscape } from './hooks';
import { useProviderEcho } from './providerEcho';
import {
  KEY_ACTIONS,
  chordLabel,
  chords,
  imeKey,
  isMac,
  label as keyLabel,
  openPlace,
  recordedChord,
  resolve,
} from './keys';
import {
  DEFAULT_CONNECTIONS,
  type Config,
  type ConnectionsConfig,
  type HostAccess,
  type KeyAction,
  type ProviderConfig,
  type Thread,
} from './types';
import { useModelCatalog } from './model-catalog';
import { modelEffort, modelEfforts, rankModels } from './models';
import type { Updates } from './UpdateControls';
import type { ChatgptAccount } from './ChatgptControls';
import { ProviderSettings } from './ProviderSettings';
import { WorkingFolder } from './WorkingFolder';
import { WorktreeCleanupSettings } from './WorktreeCleanupSettings';
import { WorktreeSettings } from './WorktreeSettings';
import { PhoneSettings } from './PhoneSettings';
import { PrivacySettings } from './PrivacySettings';
import { SharedWithProviders } from './ProviderSharing';
import { closeAllTaggedBrowserTabs } from './linkActions';
import { deleteLocalHistory } from './DeleteHistoryDialog';
import { HostsSettings } from './HostsSettings';
import { ActiveSharesSettings } from './SharePopover';
import { ByoShareSettings } from './ByoShareSettings';
import { MemoryUsageSettings } from './MemoryUsageSettings';
import { EditorFontSetting } from './EditorFontSetting';
import { FullScreenSetting } from './FullScreenSetting';
import { setOpenDevServers, useOpenDevServers } from './devServer';
import { setReportOverComposer, useReportOverComposer } from './reportPlacement';
import { sendMessageMode, sendMessageOptions, type SendMessageMode } from './sendMessage';
import { WebSearchSettings } from './WebSearchSettings';
import { AppearanceSettings } from './AppearanceSettings';
import { ChoiceTiles, PaneStartSwatch, TableSwatch, ThreadListSwatch } from './ChoiceTiles';
import { panePerThread, paneStart, type PanePlacement } from './workspacePane';
import { supportsInternalBrowser } from './workspace';
import { SearchModeSettings, searchMode } from './SearchModeSettings';
import { ThirdPartyLicenses } from './ThirdPartyLicenses';
import { getFrontendExtensions } from './extensions';
import {
  SettingsGroup,
  SettingsMore,
  SettingsPage,
  firstResult,
  searchTerms,
  useSettingsSearch,
} from './settingsSearch';
import type { SettingTarget } from './settingsIndex';
import { resetUsage, track } from './usage';

const THREAD_LIST_SIDES = [false, true].map((mirrored) => ({
  value: mirrored,
  name: mirrored ? 'Right' : 'Left',
  about: mirrored
    ? 'Mirrored: the record, the chat, then the threads'
    : 'The threads, the chat, then the record',
  swatch: <ThreadListSwatch mirrored={mirrored} />,
}));
const PANE_STARTS = (['takeover', 'beside'] as const).map((start) => ({
  value: start as PanePlacement,
  name: start === 'takeover' ? 'Tabs' : 'Sidebar',
  about:
    start === 'takeover'
      ? 'Tabs above the chat; the open one takes its place'
      : 'A sidebar beside the chat',
  swatch: <PaneStartSwatch start={start} />,
}));
/**
 * How files and views open, as tabs or a sidebar: this device's choice, which the button at the end
 * of the tab strip also switches.
 */
export function PaneStartChoice() {
  const start = paneStart.use();
  return (
    <ChoiceTiles
      label="Files and views open as"
      caption
      search="river-pilot-pane-start workspace tabs sidebar"
      value={start}
      options={PANE_STARTS}
      choose={(next) => {
        paneStart.set(next);
      }}
    />
  );
}
/**
 * Whether each thread keeps the sidebar open or closed on its own: off, one choice holds for
 * every thread.
 */
function PanePerThreadChoice() {
  const perThread = panePerThread.use() === 'thread';
  return (
    <>
      <label className="check" data-search="river-pilot-pane-per-thread sidebar per thread">
        <input
          type="checkbox"
          aria-describedby="pane-per-thread-help"
          checked={perThread}
          onChange={(event) => {
            panePerThread.set(event.target.checked ? 'thread' : 'all');
          }}
        />
        <span>Keep the sidebar open or closed per thread</span>
      </label>
      <p className="muted" id="pane-per-thread-help">
        Off, opening or closing it does so in every thread. Saved on this device.
      </p>
    </>
  );
}
const TABLE_WIDTHS = [false, true].map((fullWidth) => ({
  value: fullWidth,
  name: fullWidth ? 'Full width' : 'Text column',
  about: fullWidth
    ? 'A table uses the whole width of the chat'
    : 'A table stays within the text column',
  swatch: <TableSwatch fullWidth={fullWidth} />,
}));

const PAGES = [
  ['general', 'General'],
  ['appearance', 'Appearance'],
  ['agent', 'Agent'],
  ['endpoints', 'Providers'],
  ['hosts', 'Hosts'],
  ['phones', 'Phones'],
  ['sharing', 'Sharing'],
  ['privacy', 'Privacy'],
  ['keys', 'Keyboard'],
  ['about', 'About'],
] as const;
export type SettingsPage = (typeof PAGES)[number][0];
/** Every page of Settings, which usage analytics may name as a view opened (`usageAllowlist.json`). */
export const SETTINGS_PAGES: readonly SettingsPage[] = PAGES.map(([id]) => id);
type Page = SettingsPage;
const LABELS = Object.fromEntries(PAGES) as Record<Page, string>;

export type SettingsSectionInput =
  'general' | 'endpoints' | 'hosts' | 'phones' | 'connections' | SettingTarget;

/**
 * Resolves any Settings section prop or deep-link target — including legacy
 * `'hosts'`, `'connections'`, and `{ page: 'connections', group? }` — to a
 * current page and optional group anchor. Group matching is case-insensitive
 * only for legacy `connections`, `hosts`, and `phones` targets; other pages
 * preserve exact group names.
 */
export function resolveSettingTarget(target: SettingsSectionInput): {
  page: Page;
  group?: string;
} {
  if (typeof target === 'string') {
    return target === 'connections' ? { page: 'hosts' } : { page: target };
  }
  const normalizedGroup = target.group?.trim().toLowerCase();
  if (target.page === 'connections') {
    if (normalizedGroup === 'phones') return { page: 'phones' };
    if (normalizedGroup === 'active shares' || normalizedGroup === 'sharing') {
      return { page: 'sharing', group: 'Active Shares' };
    }
    return { page: 'hosts' };
  }
  // Single-group pages (`Hosts`, `Phones`) use an untitled group, so a target
  // naming the page's own title lands on its top group.
  if (target.page === 'hosts' && normalizedGroup === 'hosts') return { page: 'hosts' };
  if (target.page === 'phones' && normalizedGroup === 'phones') return { page: 'phones' };
  return { page: target.page, ...(target.group ? { group: target.group } : {}) };
}

/**
 * `connections.toml` as Settings shows it: what the daemon read (its
 * defaults while there is no file), with each edit not yet saved over it. An
 * edit to `null` returns a setting to its default.
 */
function connectionsShown(
  saved: ConnectionsConfig | null,
  edits: ReadonlyMap<string, { value: unknown }>,
): ConnectionsConfig {
  const shown: ConnectionsConfig = { ...DEFAULT_CONNECTIONS, ...saved };
  for (const key of ['phones', 'relays', 'lookup', 'listen', 'port', 'portMapping'] as const) {
    const edit = edits.get(`connections.${key}`);
    if (!edit) continue;
    if (edit.value === null) {
      if (key === 'lookup' || key === 'portMapping') delete shown[key];
      else (shown as unknown as Record<string, unknown>)[key] = DEFAULT_CONNECTIONS[key];
    } else (shown as unknown as Record<string, unknown>)[key] = edit.value;
  }
  return shown;
}

function nest(path: string[], value: unknown): Record<string, unknown> {
  return path.reduceRight<unknown>((inner, key) => ({ [key]: inner }), value) as Record<
    string,
    unknown
  >;
}

export function Settings({
  config,
  configPath,
  updates,
  chatgpt,
  section: initial,
  threads = [],
  sharedClient,
  close,
  fail,
}: {
  config: Config;
  configPath: string;
  updates: Updates;
  chatgpt: ChatgptAccount;
  /** The page to open on, or one group of a page to open on and scroll to. */
  section: SettingsSectionInput;
  /** The threads there are: removing a provider says which use it. */
  threads?: readonly Thread[];
  /** Whether this window is an isolated shared-client window (`SHARED_CLIENT`), where host-admin config keys are refused. */
  sharedClient?: boolean;
  close(): void;
  fail(error: unknown): void;
}) {
  const resolvedInitial = resolveSettingTarget(initial);
  const wantsReveal =
    typeof initial === 'object' ||
    initial === 'hosts' ||
    initial === 'phones' ||
    initial === 'connections';
  const wantsAddProvider = (target: SettingsSectionInput) =>
    typeof target === 'object' && target.page === 'endpoints' && Boolean(target.addProvider);
  const [section, setSection] = useState<Page>(resolvedInitial.page);
  const [addProvider, setAddProvider] = useState(() => wantsAddProvider(initial));
  const [query, setQuery] = useState('');
  // A target chosen while Settings is open ends any search and turns the page.
  const [shownInitial, setShownInitial] = useState(initial);
  const targetChanged = initial !== shownInitial;
  if (targetChanged) {
    setShownInitial(initial);
    setSection(resolvedInitial.page);
    setAddProvider(wantsAddProvider(initial));
    setQuery('');
  }
  // Typing stays on the next frame; the pages filter behind it.
  const filter = useDeferredValue(query);
  const searching = searchTerms(filter).length > 0;
  if (!targetChanged && !searching && section !== 'endpoints' && addProvider) {
    setAddProvider(false);
  }
  const searchBox = useRef<HTMLInputElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const [providerTools, setProviderTools] = useState<HTMLDivElement | null>(null);
  const results = useSettingsSearch(body, filter);
  // A group to scroll to once its page shows: one a search result's heading
  // opens, or a deep-link target when Settings opens there.
  const revealing = useRef<{ page: Page; group?: string } | null>(
    wantsReveal ? resolvedInitial : null,
  );
  const endSearch = () => {
    setQuery('');
    searchBox.current?.focus();
  };
  // Asks for a reveal again: one on the page that shows changes nothing else.
  const [revealAsked, setRevealAsked] = useState(0);
  const reveal = (id: SettingTarget['page'], group?: string) => {
    const resolved = resolveSettingTarget({ page: id, group });
    revealing.current = resolved;
    setSection(resolved.page);
    setRevealAsked((n) => n + 1);
    endSearch();
  };
  useLayoutEffect(() => {
    if (wantsReveal) revealing.current = resolveSettingTarget(initial);
  }, [initial, wantsReveal]);
  useLayoutEffect(() => {
    const pendingTarget = revealing.current;
    if (!pendingTarget || searching || section !== pendingTarget.page) return;
    revealing.current = null;
    const groups = body.current?.querySelectorAll<HTMLElement>(
      `.settings-page[data-page="${pendingTarget.page}"] .settings-group`,
    );
    const group = [...(groups ?? [])].find(
      (group) => (group.dataset.group || undefined) === pendingTarget.group,
    );
    group?.scrollIntoView?.({ block: 'start' });
  }, [searching, section, initial, revealAsked]);
  // Usage analytics: the page of Settings shown, and each one moved to.
  useEffect(() => track({ event: 'view_opened', pane: 'settings', view: section }), [section]);
  useEffect(() => {
    const find = (event: KeyboardEvent) => {
      // As in the app: an unmodified chord types in a text field instead.
      if (
        event.defaultPrevented ||
        imeKey(event) ||
        resolve(config, event)?.action !== 'find_in_chat'
      )
        return;
      // Shows where the search box has the keyboard already: nothing
      // changes, and nothing counts (`openPlace`).
      openPlace(event, document.activeElement === searchBox.current, () => {
        searchBox.current?.focus();
        searchBox.current?.select();
      });
    };
    window.addEventListener('keydown', find);
    return () => window.removeEventListener('keydown', find);
  }, [config]);
  const shown = (id: Page) => searching || section === id;
  const page = (id: Page) => ({ id, label: LABELS[id], searching });
  const catalog = useModelCatalog(config);
  // Use the thread picker's provider names, but save and search by the full model ID.
  const modelLabels = useMemo(() => {
    const rows = rankModels(catalog.list?.models ?? [], '', [], [], catalog.list?.providers);
    return new Map(
      rows.map(({ model, bare, group }) => [
        model.id,
        bare ? `${model.model} · ${group}` : model.id,
      ]),
    );
  }, [catalog.list]);
  const labelFor = (id: string) => modelLabels.get(id) ?? id;
  const modelOption = (id: string) => (
    <option key={id} value={id} data-search={id}>
      {labelFor(id)}
    </option>
  );
  const modelOptions = (saved: string) =>
    [...new Set([saved, ...modelLabels.keys()])].map(modelOption);
  const [sounds, setSounds] = useState<string[]>([]);
  const [copiedBuild, setCopiedBuild] = useState(false);
  const [edits, setEdits] = useState(new Map<string, { path: string[]; value: unknown }>());
  // The provider lists saved here that the host has not shown back yet.
  const providerEcho = useProviderEcho(config.providers);
  const reviewer = String(edits.get('review.model')?.value ?? config.review.model);
  // A listed reviewer offers its own levels and shows a saved one it lacks
  // as the high it runs at; a nickname shows the saved level as it is.
  const reviewerEffort = (() => {
    if (!config.reviewEffort) return null;
    const effort = String(edits.get('reviewEffort.effort')?.value ?? config.reviewEffort.effort);
    const listed = catalog.list?.models.find((model) => model.id === reviewer);
    if (listed)
      return {
        effort: effort && modelEffort(reviewer, effort),
        levels: modelEfforts(reviewer),
      };
    return { effort, levels: [...new Set([...modelEfforts(reviewer), effort])].filter(Boolean) };
  })();
  const queuedEdits = useRef(edits);
  const pending = useRef(new Set<Promise<boolean>>());
  const [saveState, setSaveState] = useState('');
  const [saving, setSaving] = useState(false);
  const [recording, setRecording] = useState<KeyAction | null>(null);
  useEffect(() => {
    void backend<{ sounds: string[] }>('sounds', {})
      .then((list) => setSounds(list.sounds))
      .catch(() => setSounds([]));
  }, []);
  const stage = (path: string[], value: unknown) => {
    const edit = { path, value };
    const next = new Map(queuedEdits.current).set(path.join('.'), edit);
    queuedEdits.current = next;
    setEdits(next);
    setSaveState('Unsaved changes');
    return edit;
  };
  // The staged edits already sent, which closing must not send again.
  const sent = useRef(new WeakSet<object>());
  /**
   * Saves `value` at `path`; true once the host has it, false when it could
   * not save, after telling `failed` why, for a form that says so beside it.
   */
  const set = (
    path: string[],
    value: unknown,
    failed?: (error: unknown) => void,
  ): Promise<boolean> => {
    const edit = stage(path, value);
    sent.current.add(edit);
    // A provider list is kept as it is asked for, to know its echo: the latest asked wins.
    const providers =
      path.length === 1 && path[0] === 'providers'
        ? providerEcho.ask(value as ProviderConfig[])
        : 0;
    const save = act({ action: 'set_config', patch: nest(path, value) });
    const request = save
      .then(() => {
        if (queuedEdits.current.get(path.join('.')) === edit) {
          const next = new Map(queuedEdits.current);
          next.delete(path.join('.'));
          queuedEdits.current = next;
          setEdits(next);
        }
        if (providers) providerEcho.answered(providers, true);
        if (queuedEdits.current.size === 0) setSaveState('Saved');
        return true;
      })
      .catch((error: unknown) => {
        if (providers) providerEcho.answered(providers, false);
        setSaveState('Couldn’t save a change. Done tries again.');
        failed?.(error);
        fail(error);
        return false;
      })
      .finally(() => pending.current.delete(request));
    pending.current.add(request);
    return request;
  };
  /**
   * Done: saves what is still being typed, waits for every save, and
   * closes; a change that did not save keeps Settings open to say so, and
   * Done tries it again.
   */
  const done = async () => {
    setSaving(true);
    setSaveState('Saving…');
    try {
      await Promise.all(pending.current);
      await Promise.all(
        [...queuedEdits.current.values()].map(({ path, value }) => set(path, value)),
      );
      if (queuedEdits.current.size === 0) {
        setSaveState('Saved');
        close();
      }
    } finally {
      setSaving(false);
    }
  };
  /**
   * Closing any other way (the close button, Escape, a click outside)
   * closes at once, and first sends what is still being typed: every
   * setting applies as it changes, a field once left, so no way of closing
   * drops an edit. One that fails then is reported as any save is.
   */
  const leave = () => {
    // A field still being typed in saves as it is left, its own way (the
    // working folder, a phone's address) or through `set`.
    const typing = document.activeElement;
    if (typing instanceof HTMLElement && typing.closest('.settings-window')) typing.blur();
    for (const edit of queuedEdits.current.values())
      if (!sent.current.has(edit)) void set(edit.path, edit.value);
    close();
  };
  // Escape ends a search first, then closes.
  useEscape(true, query ? endSearch : leave);
  const text = (
    path: string[],
    current: string | number,
    parse: (raw: string) => unknown = (raw) => raw,
    props: React.InputHTMLAttributes<HTMLInputElement> = {},
  ) => (
    <input
      {...props}
      data-search={path.join('.')}
      key={`${path.join('.')}:${current}`}
      defaultValue={String(edits.get(path.join('.'))?.value ?? current)}
      disabled={saving}
      onChange={(e) => {
        const value = parse(e.target.value);
        if (typeof value === 'number' && Number.isNaN(value)) return;
        stage(path, value);
      }}
      onBlur={(e) => {
        const value = parse(e.target.value);
        if (value !== current && !(typeof value === 'number' && Number.isNaN(value)))
          set(path, value);
      }}
      onKeyDown={(e) => {
        if (e.key === 'Enter' && !imeKey(e.nativeEvent)) (e.target as HTMLInputElement).blur();
      }}
    />
  );
  const capabilities = useContext(DaemonCapabilities);
  const isSharedClient = sharedClient ?? Boolean(updates.status?.clientOnly);
  const [byoProviderIds, setByoProviderIds] = useState<ReadonlySet<string>>(() => new Set());
  const reportOverComposer = useReportOverComposer();
  const openDevServers = useOpenDevServers();
  const suggestNext = suggestMyNextMessage.use();
  const sendMode = sendMessageMode.use();
  const check = (path: string[], current: boolean, label: string, badge?: string) => (
    <label className="check" data-search={path.join('.')}>
      <input
        type="checkbox"
        checked={Boolean(edits.get(path.join('.'))?.value ?? current)}
        onChange={(e) => set(path, e.target.checked)}
      />
      <span>
        {label}
        {badge && <span className="settings-badge">{badge}</span>}
      </span>
    </label>
  );
  // What only a Mac has (the camera band, the island) shows only on one.
  const mac = isMac();
  const completionPicker = () => {
    const saved = config.nextMessage?.model;
    if (saved === undefined) return null;
    const path = 'nextMessage.model';
    const value = String(edits.get(path)?.value ?? saved);
    const options = new Set([saved, value]);
    options.delete('');
    for (const model of catalog.list?.models ?? []) {
      if (model.nextMessage) options.add(model.id);
    }
    return (
      <label>
        <span>Tab completion model</span>
        <select
          data-search={path}
          aria-describedby="tab-completion-model-help"
          value={value}
          onChange={(event) => set(['nextMessage', 'model'], event.target.value)}
        >
          <option value="">Choose a model</option>
          {[...options].sort((a, b) => labelFor(a).localeCompare(labelFor(b))).map(modelOption)}
        </select>
      </label>
    );
  };
  const auto = (path: string[], current: 'auto' | 'ask', label: string) => (
    <label data-search={path.join('.')}>
      <span>{label}</span>
      <select
        value={String(edits.get(path.join('.'))?.value ?? current)}
        onChange={(e) => set(path, e.target.value)}
      >
        <option value="auto">Run without asking</option>
        <option value="ask">Ask first</option>
      </select>
    </label>
  );
  return (
    <div
      className="modal-backdrop"
      data-tauri-drag-region="deep"
      onClick={(event) => {
        if (event.target === event.currentTarget) leave();
      }}
    >
      <div
        className="modal settings-window"
        data-tauri-drag-region="false"
        role="dialog"
        aria-label="Settings"
      >
        <div className="settings-side">
          <h2>Settings</h2>
          <div className="settings-search" role="search">
            <input
              ref={searchBox}
              type="search"
              aria-label="Search settings"
              placeholder="Search settings…"
              spellCheck={false}
              autoFocus
              value={query}
              onChange={(event) => {
                if (addProvider) setAddProvider(false);
                setQuery(event.target.value);
              }}
              onKeyDown={(event) => {
                if (event.key !== 'ArrowDown' && event.key !== 'Enter') return;
                if (imeKey(event.nativeEvent) || !body.current) return;
                const first = searching && firstResult(body.current);
                if (!first) return;
                event.preventDefault();
                first.focus();
              }}
            />
            {query ? (
              <button type="button" aria-label="Clear search" onClick={endSearch}>
                ×
              </button>
            ) : (
              <kbd aria-hidden="true">{keyLabel(config, 'find_in_chat')}</kbd>
            )}
          </div>
          <nav className="settings-nav" aria-label="Settings pages">
            {PAGES.map(([id, label]) => (
              <button
                key={id}
                aria-pressed={!searching && section === id}
                disabled={searching && !results.pages[id]}
                onClick={() => {
                  if (!searching) setSection(id);
                  else
                    body.current
                      ?.querySelector(`.settings-page[data-page="${id}"]`)
                      ?.scrollIntoView({ block: 'start' });
                }}
                type="button"
              >
                {label}
                {searching && results.pages[id] ? (
                  <span className="count">{results.pages[id]}</span>
                ) : id === 'about' &&
                  !updates.status?.renamedInstance &&
                  !updates.status?.packageManager &&
                  updates.status?.available ? (
                  <span className="settings-nav-dot" aria-label="Update available" />
                ) : null}
              </button>
            ))}
          </nav>
        </div>
        <div className="settings-main">
          <div className="settings-head">
            <h3>{searching ? 'Search results' : LABELS[section]}</h3>
            {!searching && section === 'endpoints' && (
              <div className="provider-tools" ref={setProviderTools} />
            )}
            <button type="button" aria-label="Close settings" onClick={leave}>
              ×
            </button>
          </div>
          <div className="settings-body" ref={body}>
            {searching &&
              (results.total > 0 ? (
                <p className="muted settings-result-count" role="status">
                  {results.total === 1 ? '1 setting matches' : `${results.total} settings match`} “
                  {filter.trim()}”
                </p>
              ) : (
                <div className="settings-empty" role="status">
                  <strong>No settings match “{filter.trim()}”</strong>
                  <p className="muted">
                    Check the spelling or try fewer words. Settings without a control here can still
                    be set in the config file.
                  </p>
                </div>
              ))}
            {shown('general') && (
              <SettingsPage {...page('general')} reveal={reveal}>
                <SettingsGroup title="Workspace">
                  <WorkingFolder key={config.defaultWorkspace} current={config.defaultWorkspace} />
                </SettingsGroup>
                <SettingsGroup title="Worktrees">
                  <WorktreeSettings
                    key={`${config.worktrees.location}:${config.worktrees.directory}`}
                    current={config.worktrees}
                  />
                  <label>
                    <span>Branch prefix for new worktrees</span>
                    {text(['worktrees', 'branchPrefix'], config.worktrees.branchPrefix)}
                  </label>
                  {config.worktreeCleanup && (
                    <WorktreeCleanupSettings current={config.worktreeCleanup} />
                  )}
                </SettingsGroup>
                <SettingsGroup title="Notifications">
                  {check(
                    ['notifications', 'onIdle'],
                    config.notifications.onIdle,
                    'When an agent finishes or sends a notification',
                  )}
                  {check(
                    ['notifications', 'onWaiting'],
                    config.notifications.onWaiting,
                    'When the agent needs input',
                  )}
                  {check(
                    ['notifications', 'onFailed'],
                    config.notifications.onFailed,
                    'When a turn fails',
                  )}
                  <label>
                    <span>Sound</span>
                    <select
                      aria-label="Sound"
                      data-search="notifications.sound"
                      value={String(
                        edits.get('notifications.sound')?.value ?? config.notifications.sound,
                      )}
                      onChange={(e) => {
                        set(['notifications', 'sound'], e.target.value);
                        if (e.target.value)
                          void act({ action: 'preview_sound', sound: e.target.value }).catch(fail);
                      }}
                    >
                      <option value="">None</option>
                      {[...new Set([config.notifications.sound, ...sounds])]
                        .filter(Boolean)
                        .map((sound) => (
                          <option key={sound} value={sound}>
                            {sound}
                          </option>
                        ))}
                    </select>
                  </label>
                </SettingsGroup>
                <SettingsGroup title="Search">
                  {check(
                    ['search', 'toolOutput'],
                    config.search.toolOutput,
                    'Include tool output in search',
                  )}
                  <p className="muted">
                    Also finds what commands and tools printed. The index grows several times
                    larger; existing history is indexed in the background.
                  </p>
                </SettingsGroup>
                <SettingsGroup title="Browser">
                  <label className="check">
                    <input
                      type="checkbox"
                      checked={openDevServers}
                      onChange={(event) => setOpenDevServers(event.target.checked)}
                    />
                    <span>Open local servers agents start</span>
                  </label>
                  <p className="muted">
                    When an agent’s command starts a server on this computer, such as
                    http://localhost:5175, its page opens in the browser once. Saved on this device.
                  </p>
                </SettingsGroup>
                <SettingsGroup title="Power">
                  {check(
                    ['keepAwake'],
                    config.keepAwake,
                    'Keep the computer awake while agents work',
                  )}
                  {mac && (
                    <p className="muted">
                      Closing the lid still sleeps the Mac unless it is on power with an external
                      display.
                    </p>
                  )}
                </SettingsGroup>
                <SettingsGroup title="Daily">
                  {check(['daily'], config.daily, 'Daily page', 'Experimental')}
                  <p className="muted">
                    A list per day of what you plan to do, which every thread can read and check
                    off.
                  </p>
                </SettingsGroup>
              </SettingsPage>
            )}
            {shown('appearance') && (
              <SettingsPage {...page('appearance')} reveal={reveal}>
                <AppearanceSettings
                  zoomKeys={{ in: keyLabel(config, 'zoom_in'), out: keyLabel(config, 'zoom_out') }}
                  layout={
                    <SettingsGroup title="Layout">
                      <PaneStartChoice />
                      <p className="muted">
                        The button at the end of the tab strip switches between them. Saved on this
                        device.
                      </p>
                      <PanePerThreadChoice />
                      {config.webLinks && supportsInternalBrowser() && (
                        <>
                          <label className="check" data-search="webLinks.defaultBrowser">
                            <input
                              type="checkbox"
                              aria-describedby="web-links-help"
                              checked={Boolean(
                                edits.get('webLinks.defaultBrowser')?.value ??
                                config.webLinks.defaultBrowser,
                              )}
                              onChange={(event) => {
                                void set(['webLinks', 'defaultBrowser'], event.target.checked);
                              }}
                            />
                            <span>Open web links in the default browser</span>
                          </label>
                          <p className="muted" id="web-links-help">
                            Off, a link opens in a browser tab beside the chat. A link’s menu offers
                            both either way.
                          </p>
                        </>
                      )}
                      {config.prLinks && (
                        <>
                          <label className="check" data-search="prLinks.defaultBrowser">
                            <input
                              type="checkbox"
                              aria-describedby="pr-links-help"
                              checked={Boolean(
                                edits.get('prLinks.defaultBrowser')?.value ??
                                config.prLinks.defaultBrowser,
                              )}
                              onChange={(event) => {
                                void set(['prLinks', 'defaultBrowser'], event.target.checked);
                              }}
                            />
                            <span>Open pull requests in the default browser</span>
                          </label>
                          <p className="muted" id="pr-links-help">
                            Off, a pull request link opens in its thread’s PRs tab.
                          </p>
                        </>
                      )}
                      <ChoiceTiles
                        label="Thread list"
                        caption
                        search="layout.mirror mirror panes"
                        value={Boolean(edits.get('layout.mirror')?.value ?? config.layout.mirror)}
                        options={THREAD_LIST_SIDES}
                        choose={(mirror) => {
                          void set(['layout', 'mirror'], mirror);
                        }}
                      />
                      {config.sidebar && (
                        <>
                          <label
                            className="check"
                            data-search="sidebar.foldIdle sidebar collapse hide quiet"
                          >
                            <input
                              type="checkbox"
                              aria-describedby="sidebar-fold-idle-help"
                              checked={Boolean(
                                edits.get('sidebar.foldIdle')?.value ?? config.sidebar.foldIdle,
                              )}
                              onChange={(event) => {
                                void set(['sidebar', 'foldIdle'], event.target.checked);
                              }}
                            />
                            <span>Fold idle threads in the thread list</span>
                          </label>
                          <p className="muted" id="sidebar-fold-idle-help">
                            Hides quiet threads unused for an hour behind an “idle” row once a group
                            has more than four. Off shows every thread in the list.
                          </p>
                        </>
                      )}
                      {config.sidebarTabs && (
                        <>
                          <label
                            className="check"
                            data-search="sidebarTabs.needsYou sidebar tab filter waiting"
                          >
                            <input
                              type="checkbox"
                              aria-describedby="sidebar-needs-you-help"
                              checked={Boolean(
                                edits.get('sidebarTabs.needsYou')?.value ??
                                config.sidebarTabs.needsYou,
                              )}
                              onChange={(event) => {
                                void set(['sidebarTabs', 'needsYou'], event.target.checked);
                              }}
                            />
                            <span>Show the Needs you tab in the sidebar</span>
                          </label>
                          <p className="muted" id="sidebar-needs-you-help">
                            An All / Needs you switch above the thread list. Needs you lists only
                            threads that wait on you or failed.
                          </p>
                        </>
                      )}
                      {config.titleBar && (
                        <>
                          {check(
                            ['titleBar', 'warpName'],
                            config.titleBar.warpName,
                            'Show the warp in the title bar',
                          )}
                          <p className="muted">
                            Ahead of the thread’s title, as in “JEV : Captain”, here and in each
                            pane of a split.
                          </p>
                        </>
                      )}
                      <label className="check">
                        <input
                          type="checkbox"
                          checked={reportOverComposer}
                          onChange={(event) => setReportOverComposer(event.target.checked)}
                        />
                        <span>Keep the latest report over the message box</span>
                      </label>
                      <p className="muted">
                        It stays in view as the conversation scrolls, and in it too. Saved on this
                        device.
                      </p>
                      <SettingsMore>
                        <p className="muted">
                          In the thread that acts for you, its latest report or answer to you shows
                          over the message box until you reply or close it. Off, it shows only in
                          the conversation.
                        </p>
                      </SettingsMore>
                      {mac && <FullScreenSetting fail={fail} />}
                    </SettingsGroup>
                  }
                  text={
                    config.chat && (
                      <>
                        <label>
                          <span>Chat text size (px)</span>
                          {text(['chat', 'fontSize'], config.chat.fontSize, Number, {
                            'aria-label': 'Chat base font size',
                            type: 'number',
                            min: 8,
                            max: 32,
                            step: 0.5,
                          })}
                        </label>
                        <p className="muted">
                          Messages and the message box only; the rest of the window keeps its size.
                        </p>
                        {config.chatDirection && (
                          <>
                            <label>
                              <span>Chat text direction</span>
                              <select
                                aria-label="Chat text direction"
                                data-search="chatDirection.mode auto ltr rtl right-to-left left-to-right bidirectional bidi"
                                value={String(
                                  edits.get('chatDirection.mode')?.value ??
                                    config.chatDirection.mode,
                                )}
                                onChange={(event) => {
                                  void set(['chatDirection', 'mode'], event.target.value);
                                }}
                              >
                                <option value="ltr">Left to right</option>
                                <option value="auto">Automatic</option>
                                <option value="rtl">Right to left</option>
                              </select>
                            </label>
                            <p className="muted">
                              Messages and the message box only; Automatic follows each paragraph
                              and input. Code, tables, and the rest of the window stay left to
                              right.
                            </p>
                          </>
                        )}
                        {config.chatTables && (
                          <ChoiceTiles
                            label="Tables in a reply"
                            caption
                            search="chatTables.fullWidth table width"
                            value={Boolean(
                              edits.get('chatTables.fullWidth')?.value ??
                              config.chatTables.fullWidth,
                            )}
                            options={TABLE_WIDTHS}
                            choose={(fullWidth) => {
                              void set(['chatTables', 'fullWidth'], fullWidth);
                            }}
                          />
                        )}
                      </>
                    )
                  }
                />
                <SettingsGroup title="Editor">
                  <EditorFontSetting fail={fail} />
                  <label>
                    <span>Editor font size (px)</span>
                    {text(['editor', 'fontSize'], config.editor.fontSize, Number, {
                      'aria-label': 'Editor font size',
                      type: 'number',
                      min: 8,
                      max: 32,
                      step: 0.5,
                    })}
                  </label>
                  <label>
                    <span>Line spacing</span>
                    {text(['editor', 'lineHeight'], config.editor.lineHeight, Number, {
                      'aria-label': 'Editor line spacing',
                      type: 'number',
                      min: 1,
                      max: 2,
                      step: 0.05,
                    })}
                  </label>
                </SettingsGroup>
              </SettingsPage>
            )}
            {shown('agent') && (
              <SettingsPage {...page('agent')} reveal={reveal}>
                <SettingsGroup title="Model">
                  <label>
                    <span>Model for new threads</span>
                    <select
                      data-search="defaultModel"
                      value={String(edits.get('defaultModel')?.value ?? config.defaultModel)}
                      onChange={(e) => set(['defaultModel'], e.target.value)}
                    >
                      {modelOptions(config.defaultModel)}
                    </select>
                  </label>
                  <label>
                    <span>Reasoning effort</span>
                    <select
                      data-search="defaultEffort"
                      value={String(edits.get('defaultEffort')?.value ?? config.defaultEffort)}
                      onChange={(e) => set(['defaultEffort'], e.target.value)}
                    >
                      {['low', 'medium', 'high', 'xhigh'].map((level) => (
                        <option key={level}>{level}</option>
                      ))}
                    </select>
                  </label>
                  <label>
                    <span>Reviewer model</span>
                    <select
                      data-search="review.model"
                      value={reviewer}
                      onChange={(e) => set(['review', 'model'], e.target.value)}
                    >
                      {modelOptions(config.review.model)}
                    </select>
                  </label>
                  {reviewerEffort && (
                    <label>
                      <span>Reviewer reasoning effort</span>
                      <select
                        data-search="reviewEffort.effort"
                        value={reviewerEffort.effort}
                        onChange={(e) => set(['reviewEffort', 'effort'], e.target.value)}
                      >
                        <option value="">Same as the thread that starts it</option>
                        {reviewerEffort.levels.map((level) => (
                          <option key={level}>{level}</option>
                        ))}
                      </select>
                    </label>
                  )}
                  <p className="muted">
                    The reviewer checks a branch before its pull request opens (/ship), and runs any
                    reviewer thread started without its own model or effort.
                  </p>
                  <label className="check">
                    <input
                      type="checkbox"
                      aria-label="Enable Tab completion"
                      aria-describedby="suggest-next-help"
                      checked={suggestNext === 'on'}
                      onChange={(event) =>
                        suggestMyNextMessage.set(event.target.checked ? 'on' : 'off')
                      }
                    />
                    <span>Enable Tab completion</span>
                  </label>
                  <p className="muted" id="suggest-next-help">
                    Suggest my next message after a reply. Press Tab to insert it as a draft. A
                    suggestion may be prepared in the background when a thread goes idle. Saved on
                    this device.
                  </p>
                  {config.nextMessage && (
                    <>
                      {completionPicker()}
                      <p className="muted" id="tab-completion-model-help">
                        A fast model from one of this computer&apos;s providers. After each reply,
                        one small request sends it excerpts of the thread&apos;s recent messages,
                        its instructions, and whether a plan waits to be built or a question was
                        skipped (never their text; a plan you build is named by its title), and only
                        for a thread that already uses that provider. Requests through a ChatGPT
                        sign-in count toward its usage. For a chat on a linked host, choose the
                        model on that host.
                      </p>
                    </>
                  )}
                </SettingsGroup>
                <SettingsGroup title="Permissions">
                  {auto(['policy', 'edits'], config.policy.edits, 'File edits')}
                  {auto(['policy', 'shell'], config.policy.shell, 'Shell commands')}
                </SettingsGroup>
                <SettingsGroup title="Messages">
                  <label data-search="sendMessage composer enter newline multiline">
                    <span className="settings-label-stack">
                      <span>Send message</span>
                      <span className="muted" id="send-message-help">
                        Choose when Enter sends a prompt or inserts a new line
                      </span>
                    </span>
                    <select
                      aria-label="Send message"
                      aria-describedby="send-message-help"
                      value={sendMode}
                      onChange={(event) =>
                        sendMessageMode.set(event.target.value as SendMessageMode)
                      }
                    >
                      {sendMessageOptions(mac).map((option) => (
                        <option key={option.value} value={option.value}>
                          {option.label}
                        </option>
                      ))}
                    </select>
                  </label>
                  {config.sendAfterTurn && (
                    <>
                      {check(
                        ['sendAfterTurn', 'enabled'],
                        config.sendAfterTurn.enabled,
                        'Tab queues a message until the turn ends',
                      )}
                      <p className="muted">
                        Sending always steers: the message joins the running turn at its next model
                        call.
                      </p>
                    </>
                  )}
                </SettingsGroup>
                {config.webSearchMode && (
                  <SearchModeSettings
                    setting={config.webSearchMode}
                    edited={(path) => edits.get(path)?.value}
                    set={set}
                    check={check}
                  />
                )}
                {searchMode(config.webSearchMode, (path) => edits.get(path)?.value) !== 'none' && (
                  <WebSearchSettings />
                )}
                {config.memory && (
                  <SettingsGroup title="Memory">
                    {check(['memory', 'enabled'], config.memory.enabled, 'Memory', 'Experimental')}
                    <p className="muted">
                      What you ask River Pilot to remember in one thread, every thread sees on its
                      next model call. The Memory tab shows, edits and removes what is kept.
                    </p>
                    <SettingsMore>
                      <p className="muted">
                        Choose text in a message and press Remember, or open the Memory tab to see,
                        edit, and remove what is kept. An agent you ask to remember something
                        proposes it, and you confirm it there. Off keeps everything and withdraws it
                        from every thread’s next call.
                      </p>
                    </SettingsMore>
                    {capabilities.includes('memory_autonomy') && (
                      <>
                        {check(
                          ['memoryAgent', 'autonomous'],
                          config.memoryAgent?.autonomous ?? false,
                          'Let the memory agent change memories without asking',
                        )}
                        <p className="muted">
                          It decides what agents propose, and keeps memories current, instead of
                          asking you. Take back in the Memory tab restores what was there.
                        </p>
                        <SettingsMore>
                          <p className="muted">
                            The Memory thread decides what an agent you asked to remember something
                            proposes: it checks whether memory already holds it and whether it is
                            worth keeping, and puts it into effect, improves it, or retires it,
                            instead of asking you to confirm. As it reviews how memories are used it
                            also retires what no longer holds, replaces a memory with a clearer or
                            better-scoped note in its own name, and records what is missing. A
                            change takes effect in every thread that sees the memory; the Memory
                            tab’s timeline shows each with its reason, and Take back restores what
                            was there. It never rewrites your words in place and never deletes a
                            memory.
                          </p>
                        </SettingsMore>
                      </>
                    )}
                    {capabilities.includes('memory_learning') && (
                      <>
                        {check(
                          ['memory', 'inference', 'enabled'],
                          config.memory.inference?.enabled ?? false,
                          'Learn new memories from conversations',
                        )}
                        <p className="muted">
                          Twice a day the Memory thread reads the day’s conversations and keeps what
                          a later one would need.
                        </p>
                        <SettingsMore>
                          <p className="muted">
                            Twice a day the Memory thread dreams: each conversation since the last
                            dream is read by an analysis of its own, which checks the memories it
                            bears on. With this on, the analysis also says what the conversation
                            learned that a later one would need, from what you wrote, what the agent
                            replied, and what its tools returned, and the Memory thread records what
                            is worth keeping as its own notes, proposed to you or, when it may act
                            without asking, in effect at once. A conversation is read only if its
                            thread lets its transcript be read for memory, and is sent to the Memory
                            thread’s model for the analysis.
                          </p>
                        </SettingsMore>
                      </>
                    )}
                  </SettingsGroup>
                )}
                <SettingsGroup title="Sidebar">
                  {check(['warpStyling'], config.warpStyling, 'Let agents style warps and threads')}
                  <p className="muted">
                    Agents get a skill to change the fonts and colors of warps and threads in the
                    sidebar, from each thread’s next turn.
                  </p>
                </SettingsGroup>
                {config.briefs && (
                  <SettingsGroup title="Briefs">
                    {check(['briefs', 'richHtml'], config.briefs.richHtml, 'Rich HTML briefs')}
                    <p className="muted">
                      Instructs threads to write self-contained HTML briefs with inline diagrams and
                      structured layout instead of Markdown, from each thread’s next turn. HTML
                      briefs render inline in the Briefs pane regardless of this setting.
                    </p>
                  </SettingsGroup>
                )}
                <SettingsGroup title="HTML previews">
                  {check(
                    ['pageReplies'],
                    config.pageReplies,
                    'Let HTML previews and Rich HTML briefs reply to threads',
                  )}
                  <p className="muted">
                    Interactive HTML previews and Rich HTML briefs can send replies to their thread
                    when you trigger Send, Ignore, or Explain (the first time, each page or brief
                    asks whether to allow it and remembers your answer), and agents receive the
                    interactive-page skill from each thread’s next turn.
                  </p>
                </SettingsGroup>
              </SettingsPage>
            )}
            {shown('endpoints') && (
              <SettingsPage {...page('endpoints')} reveal={reveal}>
                <ProviderSettings
                  toolbar={providerTools}
                  initialProvider={
                    typeof initial === 'object' && initial.page === 'endpoints'
                      ? initial.providerId
                      : undefined
                  }
                  adding={addProvider}
                  setAdding={setAddProvider}
                  providers={
                    (edits.get('providers')?.value as ProviderConfig[] | undefined) ??
                    providerEcho.pending ??
                    config.providers
                  }
                  saved={providerEcho.pending ?? config.providers}
                  stage={(providers) => stage(['providers'], providers)}
                  save={(providers) => set(['providers'], providers)}
                  signIns={config.signIns ?? {}}
                  saveSignIn={(account, signIn) => set(['signIns', account], signIn)}
                  autoOverflowToWallet={
                    !isSharedClient && config.autoOverflowToWallet !== undefined
                      ? Boolean(
                          edits.get('autoOverflowToWallet')?.value ?? config.autoOverflowToWallet,
                        )
                      : undefined
                  }
                  saveAutoOverflowToWallet={
                    !isSharedClient && config.autoOverflowToWallet !== undefined
                      ? (enabled) => set(['autoOverflowToWallet'], enabled)
                      : undefined
                  }
                  chatgpt={chatgpt}
                  catalog={catalog}
                  threads={threads}
                  canCheck={capabilities.includes('check_provider')}
                  saving={saving}
                  fail={fail}
                />
              </SettingsPage>
            )}
            {shown('hosts') && (
              <SettingsPage {...page('hosts')} reveal={reveal}>
                <SettingsGroup data-search-also="connections GitHub CLI gh">
                  <HostsSettings
                    fail={fail}
                    sharedDaemon={config.sharedDaemon?.enabled}
                    access={
                      config.hostAccess && {
                        hosts: {
                          ...config.hostAccess.hosts,
                          // A choice shows at once, as it saves.
                          ...Object.fromEntries(
                            [...edits.values()]
                              .filter(({ path }) => path[0] === 'hostAccess' && path[1] === 'hosts')
                              .map(({ path, value }) => [path[2], value as HostAccess]),
                          ),
                        },
                      }
                    }
                    setAccess={(host, access) => set(['hostAccess', 'hosts', host], access)}
                    openPhones={() => reveal('phones')}
                  />
                </SettingsGroup>
              </SettingsPage>
            )}
            {shown('phones') && (
              <SettingsPage {...page('phones')} reveal={reveal}>
                <SettingsGroup data-search-also="connections">
                  <PhoneSettings
                    connections={
                      config.connections === undefined
                        ? undefined
                        : connectionsShown(config.connections, edits)
                    }
                    moving={config.phonesMoving ?? undefined}
                    moved={!!config.phonesMoved}
                    phones={
                      config.phones && {
                        enabled: Boolean(
                          edits.get('phones.enabled')?.value ?? config.phones.enabled,
                        ),
                        address: String(
                          edits.get('phones.address')?.value ?? config.phones.address,
                        ),
                        port: Number(edits.get('phones.port')?.value ?? config.phones.port),
                      }
                    }
                    setConnection={(key, value, failed) => set(['connections', key], value, failed)}
                    setPhone={(key, value) => set(['phones', key], value)}
                    fail={fail}
                  />
                </SettingsGroup>
              </SettingsPage>
            )}
            {shown('sharing') && (
              <SettingsPage {...page('sharing')} reveal={reveal}>
                <SettingsGroup
                  title="Active Shares"
                  data-search-also="sharing shared links live sync"
                >
                  <ActiveSharesSettings fail={fail} hiddenProviderIds={byoProviderIds} />
                </SettingsGroup>
                {!isSharedClient && (
                  <SettingsGroup
                    title="Custom Share Destinations"
                    data-search-also="custom share destination http byo"
                  >
                    <ByoShareSettings onProviderIdsChange={setByoProviderIds} />
                  </SettingsGroup>
                )}
              </SettingsPage>
            )}
            {shown('privacy') && (
              <SettingsPage {...page('privacy')} reveal={reveal}>
                <PrivacySettings
                  phones={config.connections}
                  phonesMoving={
                    config.phonesMoving == null
                      ? undefined
                      : { on: !!config.phones?.enabled, address: config.phonesMoving }
                  }
                  updates={config.updates}
                  selfUpdating={
                    !!updates.status &&
                    !updates.status.development &&
                    !updates.status.renamedInstance &&
                    !updates.status.packageManager &&
                    !updates.status.clientOnly
                  }
                  renamedInstance={
                    updates.status?.renamedInstance ? updates.status.instanceName : undefined
                  }
                  packageManager={updates.status?.packageManager}
                  configPath={configPath}
                  archiveDirectory={config.archiveDirectory}
                  shared={<SharedWithProviders />}
                  archive={
                    <>
                      <label>
                        <span>Archive folder</span>
                        {text(['archiveDirectory'], config.archiveDirectory, (raw) => raw.trim(), {
                          placeholder: 'default: <data dir>/archive',
                        })}
                      </label>
                      <p className="muted">
                        Every thread is mirrored here as JSONL and Markdown as it happens; point a
                        synced folder at it. The live database can be rebuilt from it. Takes effect
                        on the next launch.
                      </p>
                    </>
                  }
                  check={check}
                  deleteHistory={(scope) =>
                    deleteLocalHistory({
                      // A full reset is its own operation: a daemon from
                      // before full resets refuses it as unknown (out of
                      // date) rather than deleting only history.
                      ask: (id) =>
                        backend(scope === 'everything' ? 'full_reset' : 'delete_local_history', {
                          id,
                        }),
                      linked: () => backend('delete_local_history_status', {}),
                      state: () => invoke('history_state'),
                      ensure: () => invoke('ensure_daemon'),
                      seal: () => invoke('compose_seal'),
                      unseal: () => invoke('compose_unseal'),
                      // A full reset leaves usage analytics nothing to count
                      // what follows with what came before.
                      beforeReload: () =>
                        Promise.all([
                          closeAllTaggedBrowserTabs(),
                          scope === 'everything' ? resetUsage() : undefined,
                        ]),
                    })
                  }
                  go={(target) => reveal(target.page, target.group)}
                />
              </SettingsPage>
            )}
            {shown('keys') && (
              <SettingsPage {...page('keys')} reveal={reveal}>
                <SettingsGroup>
                  <p className="muted" id="shortcut-help">
                    Click a shortcut, then press the keys you want. Escape cancels; Delete or
                    Backspace clears. For numbered shortcuts, press your modifiers with any number
                    1–9. Shortcuts are saved to{' '}
                    <code>{configPath.replace(/config\.toml$/, 'keybindings.toml')}</code>, which
                    also takes several chords per action.
                  </p>
                  {config.keybindings?.errors.map((error) => (
                    <p key={error} className="key-error" role="alert">
                      {error}
                    </p>
                  ))}
                  {KEY_ACTIONS.map(([key, { label }]) => {
                    const bound =
                      (edits.has(`keys.${key}`)
                        ? chordLabel(String(edits.get(`keys.${key}`)!.value))
                        : chords(config, key).map(chordLabel).join(', ')) || 'Not set';
                    return (
                      <label key={key} className="key-row" data-search={`keys.${key} ${bound}`}>
                        <span>{label}</span>
                        <input
                          readOnly
                          aria-label={label}
                          aria-describedby="shortcut-help"
                          disabled={saving}
                          value={recording === key ? 'Press shortcut…' : bound}
                          onFocus={() => setRecording(key)}
                          onClick={() => setRecording(key)}
                          onBlur={() => {
                            setRecording(null);
                            const edit = queuedEdits.current.get(`keys.${key}`);
                            if (edit) void set(edit.path, edit.value);
                          }}
                          onKeyDown={(event) => {
                            event.stopPropagation();
                            const plain = !event.metaKey && !event.ctrlKey && !event.altKey;
                            if (event.key === 'Tab' && plain) return;
                            event.preventDefault();
                            if (event.key === 'Escape') {
                              const next = new Map(queuedEdits.current);
                              if (next.delete(`keys.${key}`)) {
                                queuedEdits.current = next;
                                setEdits(next);
                                setSaveState(next.size > 0 ? 'Unsaved changes' : '');
                              }
                              setRecording(null);
                              event.currentTarget.blur();
                              return;
                            }
                            if (event.repeat || imeKey(event.nativeEvent)) return;
                            if (
                              recording !== key &&
                              plain &&
                              (event.key === 'Enter' || event.key === ' ')
                            ) {
                              setRecording(key);
                              return;
                            }
                            const chord =
                              plain &&
                              !event.shiftKey &&
                              ['Backspace', 'Delete'].includes(event.key)
                                ? ''
                                : recordedChord(event.nativeEvent, key);
                            if (chord === null) return;
                            stage(['keys', key], chord);
                            setRecording(null);
                          }}
                        />
                      </label>
                    );
                  })}
                </SettingsGroup>
              </SettingsPage>
            )}
            {shown('about') && (
              <SettingsPage {...page('about')} reveal={reveal}>
                <SettingsGroup title={updates.status?.instanceName ?? 'River Pilot'}>
                  <div
                    className="settings-row settings-about-build"
                    data-search="version build updates"
                  >
                    <span className="row">
                      <button
                        type="button"
                        className="build-id"
                        disabled={!updates.status}
                        aria-label="Copy running app version"
                        title={
                          updates.status?.development
                            ? 'Development build; no commit ID embedded'
                            : 'Copy the running app’s build ID'
                        }
                        onClick={() => {
                          if (!updates.status) return;
                          const name = updates.status.instanceName ?? 'River Pilot';
                          void copyText(`${name} ${updates.status.currentBuildId}`)
                            .then(() => setCopiedBuild(true))
                            .catch(fail);
                        }}
                      >
                        {updates.status
                          ? `${updates.status.instanceName ?? 'River Pilot'} ${updates.status.currentBuildId}`
                          : updates.error
                            ? 'Build information unavailable'
                            : 'Loading build information…'}
                      </button>
                      <span className="muted" role="status">
                        {copiedBuild ? 'Copied' : ''}
                      </span>
                    </span>
                    <button
                      type="button"
                      className={
                        !updates.status?.renamedInstance &&
                        !updates.status?.packageManager &&
                        updates.status?.available
                          ? 'primary'
                          : undefined
                      }
                      disabled={
                        updates.phase === 'installing' ||
                        !!updates.status?.renamedInstance ||
                        !!updates.status?.packageManager
                      }
                      onClick={() => {
                        if (updates.status?.available) updates.setOpen(true);
                        else void updates.check();
                      }}
                    >
                      {!updates.status?.renamedInstance &&
                      !updates.status?.packageManager &&
                      updates.status?.available
                        ? 'Update available'
                        : 'Check for updates'}
                    </button>
                  </div>
                  {updates.status?.renamedInstance && (
                    <p className="muted">
                      Running as a renamed side-by-side instance (“
                      {updates.status.instanceName ?? 'River Pilot'}”) with isolated settings, data,
                      and daemon. Automatic and in-app updates are disabled so this copy cannot
                      overwrite the main River Pilot installation.
                    </p>
                  )}
                  {!updates.status?.renamedInstance && updates.status?.packageManager && (
                    <p className="muted">
                      Managed by system package manager ({updates.status.packageManager}). Upgrade
                      River Pilot using your system package manager.
                    </p>
                  )}
                  {getFrontendExtensions().flatMap((ext) =>
                    (ext.aboutRows?.() ?? []).map((row) => (
                      <div key={`${ext.id}:${row.label}`} className="setting-row">
                        <div>
                          <div className="setting-label">{row.label}</div>
                          <div className="setting-about">{row.value}</div>
                        </div>
                      </div>
                    )),
                  )}
                  <p className="muted">
                    River Pilot is open-source software, licensed under the Apache License, Version
                    2.0.
                  </p>
                </SettingsGroup>
                <SettingsGroup title="Memory usage">
                  <MemoryUsageSettings />
                </SettingsGroup>
                <SettingsGroup title="Third-party licenses">
                  <p className="muted">
                    River Pilot includes open-source software from others, each part under its own
                    license. Their licenses and notices follow, as this build carries them.
                  </p>
                  {/* Searched, the file's text would match nearly any word. */}
                  {!searching && <ThirdPartyLicenses />}
                </SettingsGroup>
              </SettingsPage>
            )}
          </div>
          <div className="settings-footer">
            <button
              type="button"
              className="subtle"
              title={configPath}
              onClick={() => {
                void invoke('open_config').catch(fail);
              }}
            >
              Open config file
            </button>
            <span role="status">{saveState}</span>
            <button
              type="button"
              className={edits.size > 0 ? 'primary' : undefined}
              disabled={saving}
              onClick={() => {
                void done();
              }}
            >
              {saving ? 'Saving…' : 'Done'}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
