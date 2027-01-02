import type { SettingsPage } from '../Settings';
import type { Destination } from '../destinations';
import type { FileDocument } from '../fileBuffer';
import type { Batch } from '../rows';
import type { TranscriptPage } from '../transcripts';
import type {
  Artifact,
  Config,
  Item,
  KeyAction,
  ModelOffer,
  ModelOption,
  NeedsYouNotice,
  PhoneOfferState,
  PhonePairing,
  PhoneStatus,
  ProviderConfig,
  SharingOffer,
  Snapshot,
  Thread,
} from '../types';
import type { WelcomeState } from '../Welcome';
import { stateScene } from './fixtures/states';
import {
  downStatus,
  goneStatus,
  hostedStatus,
  movingStatus,
  phonesBackend,
  phonesConnections,
  phonesStatus,
  waitingPhone,
} from './fixtures/phones';
import { CHIEF, crowdedScene, populatedScene, staffScene } from './fixtures/populated';
import { chiefEvening } from './fixtures/chiefDecisions';
import { chiefMorning } from './fixtures/chiefOfStaff';
import { flightAnalytics, flightScene } from './fixtures/flight';
import { historyReport } from './fixtures/history';
import { imagesReply } from './fixtures/images';
import composer from './fixtures/composer.json';
import { emptyStatus, emptyWork, inboxNeeds } from './fixtures/inbox';
import palette from './fixtures/palette.json';
import { inboxItems } from './fixtures/inboxItems';
import { modelHistory, modelInbox, modelPrs, modelStatus, modelTeam } from './fixtures/modelTeam';
import { overviewPrs, overviewRows, overviewStatus } from './fixtures/overview';
import { billingScenes, RECORDS_NOTHING } from './fixtures/billing';
import exits from './fixtures/exit.json';
import changes from './fixtures/changes.json';
import recorded from './fixtures/tidewatch.json';
import waiting from './fixtures/waiting.json';
import userThemes from './fixtures/userThemes.json';

/** What the daemon answers at startup, as the window reads it. */
type StartupSnapshot = Omit<Snapshot, 'activity'> & {
  config: Config;
  configPath: string;
  home: string;
  welcome: WelcomeState;
  notices?: NeedsYouNotice[];
};

/** Everything the window can ask the lab host for. */
export interface Scene {
  /** One line for the lab's index. */
  about: string;
  /** Answers by command name; `rows` and `snapshot` are the two the window starts from. */
  commands: Record<string, unknown>;
  /** Answers to `backend` calls, by method. */
  backend: Record<string, unknown>;
  transcripts: Record<string, TranscriptPage>;
  /** A thread's own reads, by thread and then by `workflow` operation or `backend` method. */
  threads: Record<string, Record<string, unknown>>;
  /** The thread the window opens on. */
  selected: string | null;
  /** The Settings page the lab selects after opening the dialog. */
  settingsPage?: SettingsPage;
  /** The destination the main pane opens on, in place of that thread's conversation. */
  destination?: Destination;
  /** A shortcut action the lab runs once the window listens, to open a dialog. */
  runs?: KeyAction;
  /** The lab keeps the scene changing once the window is up, as a busy host would (`flightSim.ts`). */
  simulates?: boolean;
}

// Recorded from a development build working in a small sample project, with
// paths, logins and hosts replaced. The casts are the one place the lab trusts
// the recording over the types; a field the window needs and the recording
// lacks shows up as a broken scene.
const rows = recorded.rows as unknown as Batch;
const snapshot = recorded.snapshot as unknown as StartupSnapshot;
const transcripts = recorded.transcripts as unknown as Record<string, TranscriptPage>;

/** Sessions other tools left on the lab's machine, for first-run setup to offer. */
const recentSessions = [
  ['claude', 'Fix the flaky retry test in the scheduler', 'scheduler', '2026-11-24'],
  ['codex', 'Add pagination to the orders endpoint', 'storefront', '2026-11-24'],
  ['claude', 'Why does the build cache miss on CI?', 'backend', '2026-11-23'],
  ['codex', 'Port the settings page to the new form components', 'dashboard', '2026-11-22'],
  ['claude', 'Draft the migration plan for Postgres 17', 'infra', '2026-11-21'],
  ['codex', 'Trim the bundle: lazy-load the chart library', 'dashboard', '2026-11-20'],
  ['claude', 'Review the auth middleware for token reuse', 'storefront', '2026-11-18'],
  ['codex', 'Write release notes for 4.2', 'mobile', '2026-11-17'],
].map(([source, title, folder, day], index) => ({
  source,
  path: `/Users/sam/.${source}/sessions/lab-${index}.jsonl`,
  cwd: `/Users/sam/Code/${folder}`,
  title,
  modified: `${day}T09:00:00Z`,
}));

const startup = {
  initialize: 0,
  frontend_ready: 0,
  startup_migration: null,
  launch_committed: true,
  compose_load: { drafts: [], pending: [], answers: [] },
  take_notification_target: null,
  take_link: null,
  app_notices: [],
  third_party_notices: null,
  retired_shared_profiles: [],
  vendor_sign_ins: [],
  swipe_between_pages: false,
  simulator_is_local_daemon: false,
  suggest_next_message: null,
  history_state: { answers: true, record: { state: 'none', id: null, serving: true } },
  extension_metadata: { flavor: { id: 'lab', productName: 'River Pilot' }, modules: [] },
  check_update: null,
  user_themes: { folder: '/Users/sam/.config/river-pilot/themes', files: [] },
  ...recorded.commands,
};

/** Example's data sharing, offered and off, in the words a service might use. */
const exampleSharing = {
  account: 'example',
  name: 'Example',
  signIn: 1,
  offered: true,
  enabled: false,
  version: 2,
  revision: 0,
  title: 'Share my conversations with Example',
  disclosure:
    'Use free models on Example by sharing your conversations with us. This includes your messages, model responses, files and tool outputs sent to free models. We use this data to improve River Pilot.\n\nWhat is shared: your requests to free models on Example and their responses. We remove text that looks like a secret, such as a password or an API key, before storing the data. We keep other information, including personal information, as sent.\n\nHow it is used: to improve Example’s models and River Pilot, including training and evaluating models. Data already used to train a model cannot be removed from it.\n\nDon’t use free models on code or data you aren’t allowed to share with Example.\n\nYou can stop sharing in Settings → Privacy. Sharing and access to free models stop with your next request. Turning off sharing or deleting your Example account does not delete data you already shared.',
  policyUrl: 'https://example.com/privacy',
  asked: false,
  promotion: {
    title: 'Free',
    label: 'Launch offer',
    text: 'Use free models on Example with data sharing on. Usage limits and terms apply.',
    models: ['claude-opus-5-6', 'gpt-6.3-astra', 'gemini-4-neon', 'kimi-3.1-pro'],
  },
};

/** `exampleSharing` after an upgrade: to a plan that offers no sharing, and to one that turned it off. */
const exampleNoSharing = {
  ...exampleSharing,
  offered: false,
  required: false,
  email: 'sam@example.com',
  title: '',
  disclosure: '',
  policyUrl: undefined,
  promotion: undefined,
  notice: RECORDS_NOTHING,
};
const exampleSharingStopped = {
  ...exampleSharing,
  required: false,
  email: 'sam@example.com',
  promotion: undefined,
  asked: true,
  notice: 'Turned off when you upgraded. You can turn it back on at any time.',
  stoppedOnUpgrade: true,
};
/** `exampleSharing` turned on, with what the service says of it. */
const exampleSharingOn = {
  ...exampleSharing,
  enabled: true,
  email: 'sam@example.com',
  promotion: undefined,
  asked: true,
  notice: 'Example records your conversations while this is on.',
};

/** One model under each kind of offer the model menu words. */
const exampleOffers: [string, ModelOffer][] = (
  [
    [
      'deepseek-v4.1-flash',
      {
        isPromo: true,
        offerLabel: 'Free for 1 month',
        promoEndsAtMs: Date.now() + 30 * 86_400_000,
        billingMode: 'included_with_payg',
      },
    ],
    [
      'glm-5.3',
      { badge: 'Launch week', isPromo: true, promoEndsAtMs: Date.now() + 5 * 86_400_000 },
    ],
    ['kimi-3.1-flash', { isFree: true }],
    ['qwen-4-max', { billingMode: 'payg' }],
    ['llama-5-large', { billingMode: 'included_with_payg' }],
    ['mistral-large-4', {}],
  ] satisfies [string, Partial<ModelOffer>][]
).map(([model, offer]) => [
  model,
  {
    requiresTraceSharing: false,
    billingMode: 'included',
    isFree: false,
    isPromo: false,
    ...offer,
  },
]);

function scene(
  about: string,
  state: {
    rows: Batch;
    snapshot: StartupSnapshot;
    selected: string | null;
    settingsPage?: SettingsPage;
    transcripts?: Record<string, TranscriptPage>;
    destination?: Destination;
    /** Threads whose recorded messages the scene leaves out. */
    unwritten?: string[];
    /** Reads that belong to no thread, over the recorded and empty ones. */
    reads?: Record<string, unknown>;
    commands?: Record<string, unknown>;
    backend?: Record<string, unknown>;
  },
): Scene {
  const shown = { ...transcripts, ...state.transcripts };
  return {
    about,
    commands: { ...startup, ...state.commands, rows: state.rows, snapshot: state.snapshot },
    backend: {
      provider_limits: { accounts: [], limits: [] },
      provider_wallets: { accounts: [], wallets: [] },
      provider_sharing: { accounts: [], offers: [] },
      provider_billing: { accounts: [], billing: [] },
      refresh_provider_billing: { accounts: [], billing: [] },
      web_search: { configured: false, today: 0, dailyLimit: 100, threadDailyLimit: 10 },
      model_route: ({ model }: { model: string }) => ({
        model,
        provider: 'example',
        providerName: 'Example',
        baseUrl: 'https://models.example.com/v1',
        api: 'Responses',
        auth: 'session:example',
      }),
      ...(state.backend ?? recorded.backend),
    },
    transcripts: Object.fromEntries(
      Object.entries(shown).filter(([id]) => !state.unwritten?.includes(id)),
    ),
    threads: {
      ...recorded.threads,
      '': {
        ...recorded.threads[''],
        activity: emptyWork,
        status_activity: emptyStatus,
        import_candidates: recentSessions,
        share_providers: { providers: [] },
        share_byo: { providers: [] },
        ...state.reads,
      },
    },
    selected: state.selected,
    settingsPage: state.settingsPage,
    destination: state.destination,
  };
}

const finishedFix = snapshot.threads.find((thread) => thread.title.startsWith('Fix '))?.id ?? null;
const stationWork = snapshot.threads.find((thread) => thread.title.startsWith('Add '))?.id ?? null;

/** The station thread with `items` as its transcript, for a scene where it waits on the user. */
function stationWaits(items: Item[]) {
  const id = stationWork ?? '';
  return {
    rows,
    snapshot,
    selected: stationWork,
    transcripts: { ...transcripts, [id]: { ...transcripts[id], items } },
  };
}
const station = transcripts[stationWork ?? '']?.items ?? [];
const asked = station.findIndex((item) => item.kind === 'question');
/** The thread as it stood when it asked: the recorded question, not yet answered. */
const unanswered: Item[] = station.slice(0, asked + 1).map((item) =>
  item.kind === 'question' && item.request
    ? {
        ...item,
        state: 'pending',
        request: {
          ...item.request,
          questions: item.request.questions?.map((question) => ({
            ...question,
            answer: undefined,
          })),
        },
      }
    : item,
);
const approvals = (waiting.approvals as unknown as Item[]).map((item) => ({
  ...item,
  threadId: stationWork ?? '',
}));

/** The recording with its threads changed in order, in the rows and the snapshot alike. */
function withThreads(patches: Partial<Thread>[]) {
  const patch = (thread: Thread) => ({
    ...thread,
    ...patches[snapshot.threads.findIndex((each) => each.id === thread.id)],
  });
  return {
    rows: {
      ...rows,
      entries: rows.entries.map((entry) =>
        entry.tbl === 'threads' && entry.row
          ? { ...entry, row: { ...entry.row, body: patch(entry.row.body as Thread) } }
          : entry,
      ),
    },
    snapshot: { ...snapshot, threads: snapshot.threads.map(patch) },
  };
}
/**
 * Settings → Providers on a host with an account (limits, credit), key
 * providers and a local server, some of them in trouble when `state` says so.
 */
function providersScene(about: string, state: 'connected' | 'attention' | 'empty'): Scene {
  const trouble = state === 'attention';
  const example: ModelOption[] = [
    { id: 'example/kimi-3.1-pro', model: 'kimi-3.1-pro', defaultContextWindow: 262_000 },
    {
      id: 'example/deepseek-v4.1-flash',
      model: 'deepseek-v4.1-flash',
      defaultContextWindow: 128_000,
    },
    {
      id: 'example/claude-opus-5-5',
      model: 'claude-opus-5-5',
      defaultContextWindow: 1_000_000,
      images: true,
    },
  ].map((model) => ({
    ...model,
    api: 'responses',
    endpoint: 'example',
    provider: 'example',
    providerName: 'Example',
    group: 'example',
    groupName: 'Example',
    efforts: ['low', 'medium', 'high'],
  }));
  const local: ModelOption[] = ['qwen3-coder:30b', 'llama4:8b'].map((model) => ({
    id: `ollama/${model}`,
    model,
    api: 'chat',
    endpoint: 'ollama',
    provider: 'ollama',
    providerName: 'Ollama',
    group: 'ollama',
    groupName: 'Ollama',
  }));
  const listed = recorded.backend.models.models as ModelOption[];
  const providers: ProviderConfig[] =
    state === 'empty'
      ? []
      : [
          {
            id: 'example',
            name: 'Example',
            preset: 'example',
            api: 'responses',
            baseUrl: 'https://models.example.com/v1',
            auth: 'bearer',
            credential: 'session:example',
          },
          ...(snapshot.config.providers as ProviderConfig[]),
          {
            id: 'ollama',
            name: 'Ollama',
            preset: 'ollama',
            api: 'chat',
            baseUrl: 'http://localhost:11434/v1',
            credential: 'none',
          },
        ];
  const threads = withThreads([
    { model: 'anthropic/claude-opus-5-5' },
    { model: 'anthropic/claude-opus-5-5' },
    { model: 'example/kimi-3.1-pro' },
    { model: 'openai/gpt-5.5' },
  ]);
  return scene(about, {
    rows: threads.rows,
    snapshot: {
      ...threads.snapshot,
      config: {
        ...snapshot.config,
        defaultModel:
          state === 'empty' ? snapshot.config.defaultModel : 'anthropic/claude-opus-5-5',
        providers,
        signIns:
          state === 'empty'
            ? {}
            : {
                example: {
                  name: 'Example',
                  issuer: 'https://auth.example.com',
                  clientId: 'river-pilot',
                },
              },
      },
    },
    selected: finishedFix,
    settingsPage: 'endpoints',
    commands: {
      sign_in_status: {
        signedIn: state !== 'empty',
        ready: state === 'connected',
        requiresReauth: trouble,
        email: 'sam@example.com',
        plan: 'pro',
        pending: false,
        error: null,
        codeSignIn: false,
        awaitingCode: false,
      },
    },
    backend: {
      ...recorded.backend,
      // Match setup's fresh install: a sign-in offer and no discovered providers.
      attach: {
        ...recorded.backend.attach,
        daemon: {
          ...recorded.backend.attach.daemon,
          capabilities: [
            ...recorded.backend.attach.daemon.capabilities,
            state === 'empty' ? 'provider_offer' : 'check_provider',
          ],
        },
      },
      check_provider: checkedProvider,
      provider_offer: { shown: true },
      models:
        state === 'empty'
          ? { models: [], errors: [], unavailable: [], providers: [] }
          : {
              models: trouble
                ? listed.filter((model) => model.provider !== 'openai')
                : [...example, ...listed, ...local],
              errors: trouble
                ? [
                    {
                      endpoint: 'openai',
                      error:
                        'listing models: OPENAI_API_KEY is not set in the environment that launched River Pilot',
                    },
                    {
                      endpoint: 'ollama',
                      error:
                        'listing models: request to models failed: error sending request: connection refused',
                    },
                  ]
                : [],
              unavailable: [],
              providers: providers.map((provider) => provider.id),
            },
      provider_presets: [
        state === 'empty'
          ? connectPreset
          : {
              id: 'example',
              name: 'Example',
              description: 'The models Example serves, with your Example account.',
              connect: 'sign-in',
              signIn: 'example',
              recommendedModel: 'kimi-3.1-pro',
              icon: 'M3 6.5A2.5 2.5 0 0 1 5.5 4h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 6.5ZM3 17.5A2.5 2.5 0 0 1 5.5 15h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 17.5Z',
              default: false,
              order: 5,
              limits: { url: 'https://models.example.com/limits' },
              wallet: { url: 'https://models.example.com/wallet' },
              providers: [],
            },
        ...recorded.backend.provider_presets.map((preset) => ({
          ...preset,
          keyPrefixes: keyPrefixes[preset.id],
          keyInEnvironment: state !== 'empty' && preset.id === 'google',
        })),
      ],
      provider_limits:
        state === 'connected'
          ? {
              accounts: ['example'],
              limits: [
                {
                  account: 'example',
                  name: 'Example',
                  signIn: 1,
                  windows: [
                    {
                      id: 'five_hour',
                      label: '5-hour',
                      usedPercent: 28,
                      remainingPercent: 72,
                      resetsAt: new Date(Date.now() + (3 * 60 + 12) * 60_000).toISOString(),
                      windowSeconds: 18_000,
                    },
                    {
                      id: 'seven_day',
                      label: 'Weekly',
                      usedPercent: 16,
                      remainingPercent: 84,
                      resetsAt: new Date(Date.now() + (4 * 24 + 6) * 3_600_000).toISOString(),
                      windowSeconds: 604_800,
                    },
                  ],
                  checkedAt: new Date().toISOString(),
                },
              ],
            }
          : { accounts: state === 'empty' ? [] : ['example'], limits: [] },
      provider_wallets:
        state === 'connected'
          ? {
              accounts: ['example'],
              wallets: [
                {
                  account: 'example',
                  name: 'Example',
                  signIn: 1,
                  walletId: 'personal',
                  walletLabel: 'Personal',
                  isTeam: false,
                  balanceMicroUsd: 18_400_000,
                  creditLimitMicroUsd: 0,
                  heldMicroUsd: 0,
                  availableMicroUsd: 18_400_000,
                  lowBalance: false,
                  canTopUp: true,
                  billingRail: 'stripe',
                  hasSavedCard: false,
                  minTopupUsd: 5,
                },
              ],
            }
          : { accounts: [], wallets: [] },
    },
  });
}

/**
 * A signed-in Example account with an invite, on a thread that uses it: a free account, whose
 * invite gives both people usage, or a `paid` one, whose invite gives only the friend any. With
 * `reached`, the thread's last turn failed on its quota; with `page`, Settings is open.
 */
function referralScene(
  about: string,
  {
    paid = false,
    reached = false,
    page,
  }: { paid?: boolean; reached?: boolean; page?: SettingsPage },
): Scene {
  const id = finishedFix ?? '';
  const turn: Partial<Thread> = {
    model: 'example/kimi-3.1-pro',
    ...(reached && { status: 'failed' }),
  };
  const items = transcripts[id]?.items ?? [];
  const failed: Item = {
    id: 'lab-quota',
    threadId: id,
    seq: (items.at(-1)?.seq ?? 0) + 1,
    kind: 'error',
    state: 'complete',
    at: '2026-11-17T07:40:00Z',
    text: 'You’ve used your free usage for now. It resets in 3 h 12 min.\n\nresponses: HTTP 429: {"error":{"code":"quota_exhausted","message":"Usage limit reached."}}',
  };
  const day = 24 * 3_600_000;
  // `&friends=0|pending|1|2` shows the same account before any friend joined, with one signed
  // up, and with one or two counted: the same use reads as less of a limit each bonus widens.
  // `&friends=5` has used every invite, and `&friends=fresh` is an account that may still enter a
  // friend's code.
  const told = typeof location === 'undefined' ? null : new URLSearchParams(location.search);
  const friends = told?.get('friends') ?? (paid ? 'paid' : '2');
  const joined = friends === 'paid' ? 1 : /^[125]$/.test(friends) ? Number(friends) : 0;
  const bonus = paid ? 0 : joined * 50;
  const used = (percent: number) => (reached ? 100 : Math.round(percent / (1 + bonus / 100)));
  const invite = (claimed = false) => ({
    account: 'example',
    name: 'Example',
    signIn: 1,
    url: 'https://example.com/pilot/i/sam-7k2q',
    code: 'sam-7k2q',
    joined,
    pending: friends === 'pending' || friends === '2' ? 1 : 0,
    cap: 5,
    reward: { percent: 50, days: 30 },
    inviterRewarded: !paid,
    ...(bonus > 0 && {
      bonus: {
        percent: bonus,
        expiresAt: new Date(Date.now() + (joined > 1 ? 24 : 30) * day - 3_600_000).toISOString(),
      },
    }),
    canClaim: friends === 'fresh' && !claimed,
  });
  return scene(about, {
    rows: {
      ...rows,
      entries: rows.entries.map((entry) =>
        entry.key === id && entry.row
          ? { ...entry, row: { ...entry.row, body: { ...(entry.row.body as object), ...turn } } }
          : entry,
      ),
    } as Batch,
    snapshot: {
      ...snapshot,
      threads: snapshot.threads.map((thread) =>
        thread.id === id ? { ...thread, ...turn } : thread,
      ),
      config: {
        ...snapshot.config,
        providers: [
          {
            id: 'example',
            name: 'Example',
            preset: 'example',
            api: 'responses',
            baseUrl: 'https://models.example.com/v1',
            auth: 'bearer',
            credential: 'session:example',
          },
          ...snapshot.config.providers,
        ],
        signIns: {
          example: { name: 'Example', issuer: 'https://auth.example.com', clientId: 'river-pilot' },
        },
      },
    } as StartupSnapshot,
    selected: id,
    settingsPage: page,
    transcripts: reached ? { [id]: { ...transcripts[id], items: [...items, failed] } } : undefined,
    commands: {
      sign_in_status: {
        signedIn: true,
        ready: true,
        requiresReauth: false,
        email: 'sam@example.com',
        plan: null,
        pending: false,
        error: null,
        codeSignIn: false,
        awaitingCode: false,
      },
    },
    backend: {
      ...recorded.backend,
      attach: {
        ...recorded.backend.attach,
        daemon: {
          ...recorded.backend.attach.daemon,
          capabilities: [...recorded.backend.attach.daemon.capabilities, 'provider_referral'],
        },
      },
      provider_presets: [
        {
          id: 'example',
          name: 'Example',
          description: 'The models Example serves, with your Example account.',
          connect: 'sign-in',
          signIn: 'example',
          icon: 'M3 6.5A2.5 2.5 0 0 1 5.5 4h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 6.5ZM3 17.5A2.5 2.5 0 0 1 5.5 15h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 17.5Z',
          default: false,
          order: 5,
          limits: { url: 'https://models.example.com/limits' },
          referral: { url: 'https://models.example.com/account/referral' },
          providers: [],
        },
        ...recorded.backend.provider_presets,
      ],
      model_route: {
        provider: 'example',
        providerName: 'Example',
        groupName: 'Example',
        model: 'kimi-3.1-pro',
        baseUrl: 'https://models.example.com/v1',
        api: 'Responses',
        auth: 'session:example',
        account: 'example',
      },
      provider_limits: {
        accounts: ['example'],
        limits: [
          {
            account: 'example',
            name: 'Example',
            signIn: 1,
            windows: [
              {
                id: 'five_hour',
                label: '5-hour',
                usedPercent: used(82),
                remainingPercent: 100 - used(82),
                resetsAt: new Date(Date.now() + (3 * 60 + 12) * 60_000).toISOString(),
                windowSeconds: 18_000,
              },
              {
                id: 'seven_day',
                label: 'Weekly',
                usedPercent: reached ? 41 : used(41),
                remainingPercent: 100 - (reached ? 41 : used(41)),
                resetsAt: new Date(Date.now() + (4 * 24 + 6) * 3_600_000).toISOString(),
                windowSeconds: 604_800,
              },
            ],
            checkedAt: new Date().toISOString(),
          },
        ],
      },
      provider_referral: { accounts: ['example'], referrals: [invite()] },
      // A friend's code is taken; the account's own, and anything else, is refused.
      provider_referral_claim: (asked?: { code?: string }) =>
        asked?.code === 'maya-4x9p'
          ? { referral: invite(true) }
          : { error: asked?.code === 'sam-7k2q' ? 'self_referral' : 'invalid_code' },
    },
  });
}

/**
 * A signed Main build, as `update_status` answers, with a newer build
 * staged over it when `staged`.
 */
function signedBuild(staged: boolean) {
  return {
    currentBuildId: '261124-3f9c2a1e',
    development: false,
    installedChannel: 'main',
    channel: 'main',
    available: staged
      ? { buildId: '261125-8d41b07c', channel: 'main', notes: null, stagedAt: 1_795_640_000 }
      : null,
    phase: staged ? 'ready' : 'idle',
    received: 0,
    total: null,
    error: null,
  };
}
/** The sample project mid-work: a thread running, one asking, and pull requests in every group. */
const working = {
  rows: overviewRows(rows),
  snapshot: { ...snapshot, needsHuman: inboxNeeds(snapshot.threads) },
  selected: finishedFix,
  reads: { pr_index: overviewPrs(snapshot.threads), status_activity: overviewStatus },
};
/** The rule behind each recorded approval; the last is a tool no setting holds. */
const reasons: Record<string, string> = {
  'lab-approval-command': 'shell',
  'lab-approval-edit': 'edits',
};
/** The station thread's row with `allowed` set, wherever the window reads the row. */
function stationAllows(allowed: string[]) {
  const grant = <T extends { id: string }>(thread: T): T =>
    thread.id === stationWork ? { ...thread, allowed } : thread;
  return {
    rows: {
      ...rows,
      entries: rows.entries.map((entry) =>
        entry.key === stationWork && entry.row
          ? { ...entry, row: { ...entry.row, body: grant(entry.row.body as Thread) } }
          : entry,
      ),
    } as Batch,
    snapshot: { ...snapshot, threads: snapshot.threads.map(grant) },
  };
}
/** The recorded daemon, saying it can allow a rule for the rest of a thread. */
const grantingDaemon = {
  ...recorded.backend,
  attach: {
    ...recorded.backend.attach,
    daemon: {
      ...recorded.backend.attach.daemon,
      capabilities: [...recorded.backend.attach.daemon.capabilities, 'approve_for_thread'],
    },
  },
};
const none = { rows: { ...rows, entries: [] }, selected: null };
const [first] = snapshot.threads;

/** The recording with one thread in the middle of a turn, and Tab set to send after it. */
function running(id: string, also: Partial<Thread> = {}) {
  const turn = { status: 'running', activeTurn: true, ...also };
  return {
    rows: {
      ...rows,
      entries: rows.entries.map((entry) =>
        entry.key === id && entry.row
          ? { ...entry, row: { ...entry.row, body: { ...(entry.row.body as object), ...turn } } }
          : entry,
      ),
    } as Batch,
    snapshot: {
      ...snapshot,
      config: { ...snapshot.config, sendAfterTurn: { enabled: true } },
      threads: snapshot.threads.map((thread) =>
        thread.id === id ? { ...thread, ...turn } : thread,
      ),
    } as StartupSnapshot,
    selected: id,
  };
}

/** The station thread's recording up to its last step of work, before the reply that folded it. */
const liveSteps = station.slice(
  0,
  station.findLastIndex((item) => item.kind === 'tool' || item.kind === 'reasoning') + 1,
);
const planned = composer.plan.threadId;
const reads = recorded.threads as Record<string, Record<string, unknown>>;
const composing = scene(
  'A running turn with a plan: Stop, the send hint, the plan strip, and @ completing files.',
  running(planned),
);

const opened = scene('Four threads in a sample project. A finished fix is open.', {
  rows,
  snapshot,
  selected: finishedFix,
});

/** The recording with some of its threads in other states, by thread title. */
function withTitled(patches: Record<string, Partial<Thread>>) {
  const patched = (thread: Thread) => ({ ...thread, ...patches[thread.title] });
  return {
    rows: {
      ...rows,
      entries: rows.entries.map((entry) =>
        entry.tbl === 'threads' && entry.row
          ? { ...entry, row: { ...entry.row, body: patched(entry.row.body as Thread) } }
          : entry,
      ),
    },
    snapshot: { ...snapshot, threads: snapshot.threads.map(patched) },
  };
}

/** The finished fix with reminders that came due before its last messages, for the strip above it. */
function reminded(about: string, texts: string[]) {
  const id = finishedFix ?? '';
  const page = transcripts[id];
  const due = texts.map((text, index): Item => ({
    id: `lab-reminder-${index}`,
    threadId: id,
    seq: index + 1,
    kind: 'system',
    state: 'complete',
    at: '2026-11-17T07:30:00Z',
    text,
  }));
  return scene(about, {
    rows,
    snapshot,
    selected: id,
    transcripts: { [id]: { ...page, items: [...due, ...page.items] } },
  });
}

function emptyPage(destination: Destination, about: string) {
  return scene(about, {
    ...none,
    snapshot: { ...snapshot, threads: [], needsHuman: [] },
    destination,
    reads: { pr_index: { prs: [], threads: [] } },
  });
}

function sampleFiles() {
  type FileRequest = { cwd: string; path: string };
  const saved = new Map<string, FileDocument>();
  let revision = 0;
  function read({ cwd, path }: FileRequest): FileDocument {
    const absolute = path.startsWith('/') ? path : `${cwd}/${path}`;
    const name = absolute.slice(cwd.length + 1);
    const content =
      name === 'README.md'
        ? '# Tidewatch\n\nCompare the tidal range at nearby stations.\n'
        : name === 'package.json'
          ? '{ "name": "tidewatch" }\n'
          : `// ${name}\nexport const stations = ["Marina", "Point", "Bay"];\n`;
    return saved.get(absolute) ?? { path: absolute, content, hash: `sample:${name}` };
  }
  return {
    list_workspace_files: composer.files,
    preview_document: (args: FileRequest) => ({ kind: 'text', document: read(args) }),
    watch_document: read,
    read_document: read,
    write_document: (args: FileRequest & { content: string }) => {
      const { path } = read(args);
      const document = { path, content: args.content, hash: `edit:${++revision}` };
      saved.set(path, document);
      return { status: 'saved', document };
    },
  };
}

function documentScene(kind: 'plan' | 'brief'): Scene {
  let document: Artifact =
    kind === 'plan'
      ? (composer.plan as Artifact)
      : {
          id: 'ab52ec04-c41f-4af1-9390-db174f101a36',
          threadId: planned,
          revision: 1,
          kind,
          title: 'Tide station comparison',
          summary: 'The third station has the largest range.',
          at: composer.plan.at,
          text: '## Tidal range\n\nThe third station has the **largest range**.\n\n| Station | Low | High |\n|---|---:|---:|\n| Marina | 0.4 m | 2.1 m |\n| Point | 0.3 m | 2.5 m |\n| Bay | 0.1 m | 3.2 m |\n\n## Next reading\n\nRepeat the measurements at the same time tomorrow.',
        };
  function update(input: {
    name?: string;
    overview?: string;
    plan?: string;
    todos?: Artifact['todos'];
    state?: Artifact['state'];
  }) {
    document = {
      ...document,
      revision: document.revision + 1,
      title: input.name ?? document.title,
      summary: input.overview ?? document.summary,
      text: input.plan ?? document.text,
      todos: input.todos ?? document.todos,
      state: input.state ?? document.state,
    };
    return document;
  }
  const title = snapshot.threads.find((thread) => thread.id === planned)!.title;
  const base = scene(
    kind === 'plan'
      ? 'An active plan in the workspace with its task checklist.'
      : 'A Markdown brief in the workspace with headings and a table.',
    {
      ...withTitled({ [title]: { document: `artifact:${document.id}` } }),
      selected: planned,
      reads: { plans: () => ({ plans: [document] }), plan: () => document },
    },
  );
  return {
    ...base,
    threads: {
      ...base.threads,
      [planned]: {
        ...reads[planned],
        details: () => ({ ...(reads[planned].details as object), artifacts: [document] }),
        [kind === 'plan' ? 'update_plan' : 'update_note']: update,
      },
    },
  };
}

/** The sample brief with images and two paths, on a host that shares by a public link. */
function shareScene(): Scene {
  const base = documentScene('brief');
  const attach = base.backend.attach as typeof recorded.backend.attach;
  const drawing = (color: string, line: string) =>
    `data:image/svg+xml,${encodeURIComponent(
      `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 90"><rect width="160" height="90" fill="#f7f7f5"/><path d="${line}" fill="none" stroke="${color}" stroke-width="3"/></svg>`,
    )}`;
  return {
    ...base,
    about: 'A brief with images and two paths, to open Share on.',
    backend: {
      ...base.backend,
      attach: {
        ...attach,
        daemon: {
          ...attach.daemon,
          capabilities: [...attach.daemon.capabilities, 'peer_share_preview'],
        },
      },
    },
    threads: {
      ...base.threads,
      [planned]: {
        ...base.threads[planned],
        share_list: { shares: [] },
        share_providers: {
          providers: [
            {
              id: 'github-gist',
              label: 'GitHub · Gist',
              audienceKind: 'anyone_with_link',
              audienceLabel: 'Anyone with the link',
              capabilities: { liveUpdates: true, supportsEmailAcl: false },
              status: { kind: 'ready' },
              historyNote:
                'Anyone with the link can also open earlier versions, with their images, until you revoke it.',
            },
          ],
        },
        share_preview: {
          images: [
            {
              sha256: 'range',
              name: 'range.png',
              alt: 'Tidal range at the three stations',
              path: '~/tides/figures/range.png',
              elsewhere: false,
              sizeBytes: 48_200,
              thumbnail: drawing('#2f7f86', 'M8 60Q28 10 48 50T88 45T128 40T152 30'),
              isNew: true,
              picked: true,
            },
            {
              sha256: 'map',
              name: 'map.png',
              alt: 'Where the stations are',
              path: '~/tides/figures/map.png',
              elsewhere: false,
              sizeBytes: 91_500,
              thumbnail: drawing('#8a5a2b', 'M10 80L40 50L60 62L95 20L120 45L150 12'),
              isNew: true,
              picked: true,
            },
            {
              sha256: 'harbour',
              name: 'harbour.jpg',
              alt: 'The harbour at low water',
              path: '~/Pictures/harbour.jpg',
              elsewhere: true,
              sizeBytes: 310_000,
              thumbnail: drawing('#4a6fa5', 'M5 65H155M30 65V35L55 65M95 65V25L130 65'),
              isNew: true,
              picked: false,
            },
          ],
          leftOut: [
            {
              name: 'flow.svg',
              alt: 'How the readings are joined',
              reason: 'SVG drawings can’t be included yet.',
            },
          ],
          paths: ['/Users/ann/tides/raw/2026.csv', '~/tides/notes.md'],
        },
      },
    },
  };
}

/** `base` with the daemon's derived views replaced: outstanding requests and closable threads. */
function withViews(base: Scene, views: unknown): Scene {
  return { ...base, commands: { ...base.commands, views } };
}

const [welcome, fix, explain, stationThread] = snapshot.threads;
const waitingOn = [fix, explain].map((target) => ({
  id: `lab-request-${target.id}`,
  callerId: welcome.id,
  threadId: target.id,
  state: 'active',
  summary: '',
}));
const inbox = inboxItems(snapshot.threads, rows);

/** `threads` with the Changes tab open on the finished fix, as a daemon that reads diffs shows it. */
function changesScene(): Scene {
  const base = scene('A finished fix with its Changes tab open: five files against main.', {
    rows: {
      ...rows,
      entries: rows.entries.map((entry) =>
        entry.key === finishedFix && entry.row
          ? {
              ...entry,
              row: { ...entry.row, body: { ...(entry.row.body as object), document: 'changes' } },
            }
          : entry,
      ),
    },
    snapshot: {
      ...snapshot,
      threads: snapshot.threads.map((thread) =>
        thread.id === finishedFix ? { ...thread, document: 'changes' } : thread,
      ),
    },
    selected: finishedFix,
  });
  const { attach } = recorded.backend;
  return {
    ...base,
    backend: {
      ...base.backend,
      attach: {
        ...attach,
        daemon: { ...attach.daemon, capabilities: [...attach.daemon.capabilities, 'thread_diff'] },
      },
    },
    threads: finishedFix
      ? { ...base.threads, [finishedFix]: { ...base.threads[finishedFix], thread_diff: changes } }
      : base.threads,
  };
}

/** The sample project in a busy week, each sample thread answering reads as its source does. */
function populated(): Scene {
  const { threadReads, ...state } = populatedScene(
    rows,
    snapshot,
    transcripts,
    recorded.threads as Record<string, Record<string, unknown>>,
    stationWork,
  );
  const chief = state.snapshot.threads.find((thread) => thread.id === CHIEF)!;
  const { page, needs } = chiefMorning(chief, state.snapshot.threads);
  const base = scene(
    'A busy week with a Chief of Staff: threads at work, asking, delegating, sleeping and failed, with a backlog and retired ones.',
    {
      ...state,
      snapshot: { ...state.snapshot, needsHuman: needs },
      transcripts: { ...state.transcripts, [CHIEF]: page },
    },
  );
  return { ...base, threads: { ...base.threads, ...threadReads } };
}

/** About eighty threads in four projects, run by a Chief of Staff. */
function crowded(): Scene {
  const { threadReads, ...state } = crowdedScene(
    rows,
    snapshot,
    transcripts,
    recorded.threads as Record<string, Record<string, unknown>>,
  );
  const base = scene(
    'Lots of threads: four projects of work, all reporting to a Chief of Staff that runs them.',
    state,
  );
  return { ...base, threads: { ...base.threads, ...threadReads } };
}

/** The crowded sidebar on a daemon that can put one thread under another (`set_parent`). */
function moveUnder(): Scene {
  const base = crowded();
  const { attach } = recorded.backend;
  return {
    ...base,
    about:
      'Workers at the top of their warps: right-click one and open Move under… to put it under another thread there.',
    backend: {
      ...base.backend,
      attach: {
        ...attach,
        daemon: { ...attach.daemon, capabilities: [...attach.daemon.capabilities, 'set_parent'] },
      },
    },
  };
}

/** An ML lab with every warp at work, which the lab keeps moving. */
function flight(): Scene {
  const { threadReads, backend, ...state } = flightScene(rows, snapshot, transcripts, reads);
  const base = scene(
    'A lab in flight: thirteen warps and 130 threads, some forty at work, launching, asking, failing and finishing by themselves. `__riverPilotLab.flight` stops, starts and bursts it.',
    { ...state, backend: { ...recorded.backend, ...backend } },
  );
  return {
    ...base,
    threads: {
      ...base.threads,
      ...threadReads,
      // Analytics for whatever window the page asks for.
      '': { ...base.threads[''], ...threadReads[''], analytics: flightAnalytics },
    },
    simulates: true,
  };
}

/** The Chief of Staff as home: open from the first icon, with three decisions in its morning. */
function chiefHome(): Scene {
  const { threadReads, ...state } = crowdedScene(
    rows,
    snapshot,
    transcripts,
    recorded.threads as Record<string, Record<string, unknown>>,
  );
  const chief = state.snapshot.threads.find((thread) => thread.id === CHIEF)!;
  const { page, needs } = chiefMorning(chief, state.snapshot.threads);
  // The workers' own asks fill the rest of the Inbox: a question, an approval,
  // a pull request, an action, and their decisions.
  const workers = inboxItems(state.snapshot.threads, state.rows);
  const base = scene(
    'The Chief of Staff as home: the first icon opens it, its decisions in its conversation, and a full Inbox.',
    {
      ...state,
      rows: workers.rows,
      snapshot: { ...state.snapshot, needsHuman: [...needs, ...workers.needs] },
      transcripts: { ...state.transcripts, [CHIEF]: page },
    },
  );
  return { ...base, threads: { ...base.threads, ...threadReads } };
}

/** The Chief of Staff in its own warp, with a worker under it, among a team's warps. */
function chiefInWarp(): Scene {
  const { threadReads, ...state } = staffScene(
    rows,
    snapshot,
    transcripts,
    recorded.threads as Record<string, Record<string, unknown>>,
  );
  const chief = state.snapshot.threads.find((thread) => thread.id === CHIEF)!;
  const { page, needs } = chiefMorning(chief, state.snapshot.threads);
  // Open on another Staff thread, so the first icon's dot shows what is new until the Chief of Staff opens.
  const beside = state.snapshot.threads.find(
    (thread) => thread.warp === chief.warp && thread.id !== CHIEF && thread.placement === 'active',
  );
  const base = scene(
    'A Chief of Staff in its Staff warp with a worker of its own: a standard row in its warp; the first icon has a dot for its new decisions until it opens.',
    {
      ...state,
      selected: beside?.id ?? CHIEF,
      snapshot: { ...state.snapshot, needsHuman: needs },
      transcripts: { ...state.transcripts, [CHIEF]: page },
    },
  );
  return { ...base, threads: { ...base.threads, ...threadReads } };
}

function chiefDecisions(delegate = true, lone?: string): Scene {
  const { threadReads, ...state } = staffScene(
    rows,
    snapshot,
    transcripts,
    recorded.threads as Record<string, Record<string, unknown>>,
  );
  const worker = (thread: Thread) =>
    thread.id === CHIEF && !delegate
      ? { ...thread, delegate: false, title: 'Release worker' }
      : thread;
  const threads = state.snapshot.threads.map(worker);
  const shown = {
    ...state.rows,
    entries: state.rows.entries.map((entry) =>
      entry.tbl === 'threads' && entry.row
        ? { ...entry, row: { ...entry.row, body: worker(entry.row.body as Thread) } }
        : entry,
    ) as typeof state.rows.entries,
  };
  const chief = threads.find((thread) => thread.id === CHIEF)!;
  const evening = chiefEvening(chief, threads, lone === 'eve-orders');
  const open = (item: Item) => !lone || item.kind !== 'question' || item.state !== 'pending';
  const page = lone
    ? {
        ...evening.page,
        items: evening.page.items.filter((item) => open(item) || item.id === lone),
      }
    : evening.page;
  const needs = lone ? evening.needs.filter((need) => need.itemId === lone) : evening.needs;
  const base = scene(
    lone
      ? 'A thread with one open decision: it shows open over the message box, and the message box keeps the keyboard.'
      : delegate
        ? "A Chief of Staff's evening: its open decisions sit over the message box."
        : 'The same evening on a thread that does not act for the user: its decisions sit over the message box too.',
    {
      ...state,
      rows: shown,
      snapshot: { ...state.snapshot, threads, needsHuman: needs },
      transcripts: { ...state.transcripts, [CHIEF]: page },
    },
  );
  return { ...base, threads: { ...base.threads, ...threadReads } };
}

/**
 * A team pretraining a code model, in the four places the setup wizard's
 * pictures (`src/setup/`) are taken from: its warp, its week in History, its
 * Inbox, and its pull requests.
 */
function setupScenes() {
  const { threadReads, ...team } = modelTeam(rows, snapshot, transcripts, reads);
  const threads = team.snapshot.threads;
  const inboxed = modelInbox(threads, team.rows);
  const counted = { status_activity: modelStatus };
  const shown = (about: string, state: Parameters<typeof scene>[1]): Scene => {
    const base = scene(about, state);
    return { ...base, threads: { ...base.threads, ...threadReads } };
  };
  return {
    'setup-warp': shown(
      "For the setup wizard's pictures: a team pretraining a code model, its three warps mostly at work. No thread is open.",
      { ...team, selected: null, reads: counted },
    ),
    'setup-history': shown("For the setup wizard's pictures: that team's week in History.", {
      ...team,
      destination: 'history',
      reads: { ...counted, activity: modelHistory(threads) },
    }),
    'setup-inbox': shown(
      "For the setup wizard's pictures: that team's Inbox, with a question, an approval, a pull request and an action.",
      {
        ...team,
        rows: inboxed.rows,
        snapshot: { ...team.snapshot, needsHuman: inboxed.needs },
        destination: 'inbox',
        reads: counted,
      },
    ),
    'setup-prs': shown(
      "For the setup wizard's pictures: that team's pull requests, the first ready to merge with its checks passed.",
      { ...team, destination: 'prs', reads: { ...counted, pr_index: modelPrs(threads) } },
    ),
  };
}

/** Settings over the sample project, with Phones answering as `phones.ts` says and its code as `offer`. */
function phonesScene(
  about: string,
  offer: PhoneOfferState,
  status: PhoneStatus = phonesStatus,
  code?: Partial<PhonePairing>,
) {
  const { connections, setting } = status;
  const config = {
    ...snapshot.config,
    connections,
    hostedRelays: status.hosted?.chosen,
    // Only a computer whose move waits still has the older setting.
    ...(setting && { phones: setting, phonesMoving: setting.address }),
  };
  return scene(about, {
    rows,
    snapshot: { ...snapshot, config },
    selected: finishedFix,
    settingsPage: 'phones',
    backend: {
      ...recorded.backend,
      ...phonesBackend(offer, status, code),
    },
  });
}

/** How each recorded key preset's keys start, as a host that knows would say. */
const keyPrefixes: Record<string, string[]> = {
  openai: ['sk-proj-'],
  anthropic: ['sk-ant-'],
  google: ['AIza'],
  openrouter: ['sk-or-'],
  groq: ['gsk_'],
  xai: ['xai-'],
};

/**
 * What the lab's host answers a check of a provider not yet saved, after a moment so the
 * check can be watched: Ollama runs and LM Studio does not, a variable in the environment
 * holds a good key, and a typed key is accepted where it starts as its provider's keys do.
 */
function checkedProvider({ provider }: { provider: { baseUrl: string; credential: string } }) {
  const answer = () => {
    const { host } = new URL(provider.baseUrl);
    if (host === 'localhost:11434')
      return { models: ['qwen-4-coder', 'llama-5-70b', 'kimi-3.1-pro', 'glm-5.3-flash'] };
    if (host.startsWith('localhost'))
      return {
        error: `request to models failed: error sending request for url (${provider.baseUrl}/models)`,
      };
    const preset = recorded.backend.provider_presets.find((each) =>
      each.providers.some((template) => template.baseUrl === provider.baseUrl),
    );
    const starts = keyPrefixes[preset?.id ?? ''] ?? [];
    const accepted =
      provider.credential.startsWith('env:') ||
      starts.some((prefix) => provider.credential.startsWith(`token:${prefix}`));
    if (!accepted) return { error: 'models: HTTP 401 Unauthorized: No auth credentials found' };
    return {
      models: ['auto-code', ...[...Array(311).keys()].map((at) => `model-${at + 1}`)],
    };
  };
  return new Promise((resolve) => setTimeout(() => resolve(answer()), 900));
}

/** The same sign-in is available in setup and in an empty Providers list. */
const connectPreset = {
  id: 'example',
  name: 'Example',
  description: 'The models Example serves, with your Example account. Signing in is optional.',
  connect: 'sign-in',
  signIn: 'example',
  firstRun: true,
  offer: {
    badge: 'Launch offer',
    title: 'Free tokens',
    text: 'Sign in with an Example account and use its models at no cost. Limits apply.',
    ground: ['#0a1433', '#183584', '#1f4196'],
    mark: ['#ffffff', '#f0f4ff', '#e3ebff'],
    headline: ['Free tokens'],
    tagline: 'Use the latest models',
    models: [
      { name: 'Model One', free: true },
      { name: 'Model Two', free: true },
      { name: 'Model Three' },
    ],
  },
  // A neutral mark of the lab's own, two rounded bars, for the offer's pattern.
  icon: 'M3 6.5A2.5 2.5 0 0 1 5.5 4h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 6.5ZM3 17.5A2.5 2.5 0 0 1 5.5 15h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 17.5Z',
  default: true,
  order: 5,
  oauth: { name: 'Example', issuer: 'https://auth.example.com', clientId: 'river-pilot' },
  providers: [
    {
      id: 'example',
      name: 'Example',
      api: 'responses',
      baseUrl: 'https://models.example.com/v1',
      auth: 'bearer',
      credential: 'session:example',
    },
  ],
};

/** Setup's Connect step where the sign-in has an offer, in its card: on a fresh install, or
    with two providers `added` and more found on the computer. */
function connectOffer(about: string, added: boolean): Scene {
  return scene(about, {
    ...none,
    snapshot: {
      ...snapshot,
      config: {
        ...snapshot.config,
        providers: added
          ? snapshot.config.providers.filter((provider) => provider.id !== 'google')
          : [],
        signIns: {},
      },
      threads: [],
      welcome: { threadId: null, dismissed: false },
    },
    backend: {
      ...recorded.backend,
      attach: {
        ...recorded.backend.attach,
        daemon: {
          ...recorded.backend.attach.daemon,
          // Nothing is found on a fresh install's computer: its host looks for nothing.
          capabilities: [
            ...recorded.backend.attach.daemon.capabilities,
            ...(added ? ['check_provider'] : []),
            'provider_offer',
          ],
        },
      },
      check_provider: checkedProvider,
      // Its service says the offer is on, so its card shows.
      provider_offer: { shown: true },
      welcome_connectivity: {
        __error: 'No provider is ready. default: No model provider is configured',
      },
      provider_presets: [
        connectPreset,
        ...recorded.backend.provider_presets.map((preset) => ({
          ...preset,
          keyPrefixes: keyPrefixes[preset.id],
          keyInEnvironment: added && preset.id === 'google',
        })),
      ],
    },
  });
}

/** Settings open on Privacy, with an account's data sharing in the state `offer`, if it has any. */
const privacySettings = (about: string, offer?: SharingOffer): Scene =>
  scene(about, {
    rows,
    snapshot: {
      ...snapshot,
      config: { ...snapshot.config, updates: { automatic: true } },
    },
    selected: finishedFix,
    settingsPage: 'privacy',
    commands: { update_status: signedBuild(false) },
    ...(offer && {
      backend: {
        ...recorded.backend,
        provider_sharing: { accounts: [offer.account], offers: [offer] },
        provider_sharing_set: {
          offer: {
            ...offer,
            enabled: !offer.enabled,
            notice: undefined,
            stoppedOnUpgrade: false,
            revision: 1,
          },
          changed: false,
        },
      },
    }),
  });

/** Settings open on Providers, with the account's billing in one of its states. */
const billingSettings = (
  about: string,
  state: (typeof billingScenes)[keyof typeof billingScenes],
): Scene =>
  scene(about, {
    rows,
    snapshot: { ...snapshot, config: { ...snapshot.config, ...state.config } },
    selected: finishedFix,
    settingsPage: 'endpoints',
    commands: state.commands,
    backend: { ...recorded.backend, ...state.backend },
  });

export const scenes = {
  threads: opened,
  turn: scene(
    'A finished thread of edits and commands: the work summary, command cards, diffs and the concluding reply.',
    { rows, snapshot, selected: stationWork },
  ),
  states: scene(
    'One thread per sidebar state: the six shapes, and what each row says beside its title.',
    stateScene(rows, snapshot),
  ),
  populated: populated(),
  crowded: crowded(),
  'move-under': moveUnder(),
  flight: flight(),
  'chief-hint': { ...opened, about: 'The first invitation to set up a Chief of Staff.' },
  chief: chiefHome(),
  'chief-warp': chiefInWarp(),
  'chief-decisions': chiefDecisions(),
  'thread-decisions': chiefDecisions(false),
  'thread-decision': chiefDecisions(false, 'eve-repeats'),
  'thread-decision-long': chiefDecisions(false, 'eve-orders'),
  ...setupScenes(),
  settings: {
    ...opened,
    about: 'General settings over the sample project.',
    settingsPage: 'general',
  },
  'settings-agent': {
    ...opened,
    about: 'Agent settings, model defaults and reviewer.',
    settingsPage: 'agent',
  },
  'settings-sharing': {
    ...opened,
    about: 'Sharing providers and default audience.',
    settingsPage: 'sharing',
  },
  'settings-privacy': privacySettings('Privacy and local history, in a build that updates itself.'),
  'settings-privacy-no-sharing': privacySettings(
    'Privacy for an account on a plan that offers no data sharing: what its provider says, and no switch.',
    exampleNoSharing,
  ),
  'settings-privacy-sharing-stopped': privacySettings(
    'Privacy after an upgrade turned data sharing off: the switch, off, and why.',
    exampleSharingStopped,
  ),
  'settings-privacy-sharing-on-notice': privacySettings(
    'Privacy with data sharing on: the switch, on, and what its provider says of it.',
    exampleSharingOn,
  ),
  'settings-keys': { ...opened, about: 'Keyboard shortcuts and bindings.', settingsPage: 'keys' },
  'settings-about': {
    ...opened,
    about: 'About this build, updates and licenses.',
    settingsPage: 'about',
  },
  phones: phonesScene(
    'Settings → Phones on a computer the update moved to Iroh: the once-only notice, public relays, and two phones, one direct and one relayed.',
    { state: 'open', expiresAt: Date.now() + 10 * 60_000, remaining: 600 },
  ),
  'phones-hosted': phonesScene(
    'Phones in a build that offers River Pilot’s relays, chosen and in use.',
    { state: 'open', expiresAt: Date.now() + 10 * 60_000, remaining: 600 },
    hostedStatus,
  ),
  'phones-hosted-down': phonesScene(
    'Phones with River Pilot’s relays chosen but not used, because they stopped answering.',
    { state: 'open', expiresAt: Date.now() + 10 * 60_000, remaining: 600 },
    downStatus,
  ),
  'phones-new-code': phonesScene(
    'Phones, with a code from before this computer’s relays changed, once Pair a phone is clicked: it may work only on the same network or VPN, and New code makes another.',
    {
      state: 'open',
      expiresAt: Date.now() + 10 * 60_000,
      remaining: 540,
      relay: 'https://relay-b.example./',
    },
    hostedStatus,
    { relay: 'https://relay-a.example./' },
  ),
  'phones-button': scene(
    'The title bar’s phone button, with one phone connected: click it for the popover that allows, pairs and lists phones.',
    {
      rows,
      snapshot: { ...snapshot, config: { ...snapshot.config, connections: phonesConnections } },
      selected: finishedFix,
      backend: { ...recorded.backend, ...phonesBackend(waitingPhone) },
    },
  ),
  'phones-button-off': scene(
    'The title bar’s phone button before a phone is paired: its popover says what phones are for, and offers the iPhone app.',
    {
      rows,
      snapshot: {
        ...snapshot,
        config: { ...snapshot.config, connections: { ...phonesConnections, phones: false } },
      },
      selected: finishedFix,
      backend: {
        ...recorded.backend,
        ...phonesBackend(
          { state: 'closed' },
          { ...phonesStatus, connections: null, endpoint: { state: 'off' }, phones: [] },
        ),
        // A preset that says where the iPhone app is.
        provider_presets: recorded.backend.provider_presets.map((preset, index) =>
          index
            ? preset
            : {
                ...preset,
                iosAppUrl: 'https://example.com/ios',
                icon: 'M3 6.5A2.5 2.5 0 0 1 5.5 4h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 6.5ZM3 17.5A2.5 2.5 0 0 1 5.5 15h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 17.5Z',
                offer: {
                  badge: '',
                  title: '',
                  text: '',
                  ground: ['#0a1433', '#183584', '#1f4196'],
                },
              },
        ),
      },
    },
  ),
  'phones-allow': phonesScene(
    'Phones, with a phone waiting for Allow once Pair a phone is clicked: its name, its model and its six digits.',
    waitingPhone,
  ),
  'phones-moving': phonesScene(
    'Phones while the move from wss:// waits for its name to resolve: only the switch, where older apps connect, and the paired phone.',
    { state: 'closed' },
    movingStatus,
  ),
  'phones-move-now': phonesScene(
    'Phones while the move from wss:// waits for a name that is gone: where phones connect now, chosen on the click.',
    { state: 'closed' },
    goneStatus,
  ),
  'phones-leaked': phonesScene(
    'Phones, with a code two phones presented, once Pair a phone is clicked: both refused, and the code may have been seen.',
    { state: 'leaked' },
  ),
  question: scene(
    "A thread waits on two questions, open in the composer's place.",
    stationWaits(unanswered),
  ),
  approval: scene(
    'A thread waits on three approvals: a command, then an edit, then another tool.',
    stationWaits([...station, ...approvals]),
  ),
  destinations: scene('The Inbox, with two things waiting. The sidebar opens the other two.', {
    rows,
    snapshot: { ...snapshot, needsHuman: inboxNeeds(snapshot.threads) },
    selected: finishedFix,
    destination: 'inbox',
  }),
  update: scene(
    "A build staged while two turns run: the status bar's Update client. Clicking it waits for the turns, with Restart now and × to cancel.",
    {
      ...withThreads([{}, {}, { status: 'running' }, { status: 'running' }]),
      selected: finishedFix,
      // Under the drain the turns keep running, so the restart waits for them.
      commands: {
        update_status: signedBuild(true),
        restart_drain: 2,
        restart_turns: 2,
        release_restart: null,
        install_update: null,
      },
    },
  ),
  'update-restart-failed': scene(
    'A build staged whose restart cannot drain the daemon: clicking Update client says Restart failed, with Retry and ×.',
    {
      rows,
      snapshot,
      selected: finishedFix,
      commands: {
        update_status: signedBuild(true),
        restart_drain: { __error: 'river-pilot-daemon cannot hold new turns for a restart' },
        release_restart: null,
      },
    },
  ),
  'update-check-failed': scene(
    'No build staged and the last background check failed: the status bar says Update failed, which opens the update dialog with Retry; × hides it.',
    {
      rows,
      snapshot,
      selected: finishedFix,
      commands: {
        update_status: {
          ...signedBuild(false),
          error:
            'Reading the main channel failed: gh api repos/riverai-org/river-pilot/releases/tags/main: error connecting to api.github.com',
          failed: 'check',
        },
        check_update: { __error: 'Checking for updates did not finish within 20 minutes' },
      },
    },
  ),
  'update-behind': scene(
    'A main build with the release channel selected, whose build is older: Check for updates says so and offers to go back.',
    {
      rows,
      snapshot,
      selected: finishedFix,
      commands: {
        update_status: {
          ...signedBuild(false),
          channel: 'release',
          behind: { buildId: '261120-5afec96b' },
        },
        go_back_update: {
          ...signedBuild(false),
          channel: 'release',
          available: { buildId: '261120-5afec96b', channel: 'release', notes: null, back: true },
          phase: 'ready',
        },
      },
    },
  ),
  'update-failed': scene(
    'A staged build whose restart fails: Restart, and the prompt says why and offers Retry.',
    {
      rows,
      snapshot,
      selected: finishedFix,
      commands: {
        update_status: signedBuild(true),
        restart_drain: 0,
        release_restart: null,
        install_update: {
          __error:
            'river-pilot-installer did not take over the restart within 150s; details in ~/.local/state/river-pilot/installer-ai.river.pilot/installer.log',
        },
      },
    },
  ),
  'find-in-chat': {
    ...opened,
    about: 'Find text in a finished conversation. Try “rounding”.',
    runs: 'find_in_chat',
  },
  'quick-open': {
    ...opened,
    about: 'Find a file in the sample project by name.',
    commands: { ...opened.commands, ...sampleFiles() },
    runs: 'quick_open',
  },
  'model-menu': {
    ...opened,
    about: 'Pick a model and adjust reasoning effort.',
    runs: 'model_palette',
  },
  plan: documentScene('plan'),
  brief: documentScene('brief'),
  share: shareScene(),
  'empty-inbox': emptyPage('inbox', 'Inbox with no open decisions or approvals.'),
  'empty-history': emptyPage('history', 'History before the first recorded outcome.'),
  'empty-prs': emptyPage('prs', 'Pull requests before any are attached.'),
  'thread-menu': scene(
    'Threads to right-click: one persists, one sleeps, one is held in the backlog. The menu bar needs the app.',
    {
      ...withThreads([
        { persistent: { tickSecs: 3600 } },
        {},
        { sleep: { until: '2026-11-18T09:00:00.000Z', reminder: '', pending: false } },
        { placement: 'backlog', hold: 'Waiting for the release' },
      ]),
      selected: finishedFix,
    },
  ),
  inbox: scene('The Inbox with one of each kind: answer the question or the approval in place.', {
    rows: inbox.rows,
    snapshot: { ...snapshot, needsHuman: inbox.needs },
    selected: finishedFix,
    destination: 'inbox',
  }),
  'pull-requests': scene('Pull requests grouped by what happens next, one of them selected.', {
    ...working,
    destination: 'prs',
  }),
  mirrored: scene('The panes in the opposite order, with two things waiting in the Inbox.', {
    rows,
    snapshot: {
      ...snapshot,
      config: { ...snapshot.config, layout: { ...snapshot.config.layout, mirror: true } },
      needsHuman: inboxNeeds(snapshot.threads),
    },
    selected: finishedFix,
  }),
  exit: scene(
    'A test run that exited non-zero, marked on its row and in the summary, and a search that found nothing, unmarked.',
    {
      rows,
      snapshot,
      selected: exits.threadId,
      transcripts: { [exits.threadId]: exits as unknown as TranscriptPage },
    },
  ),
  changes: changesScene(),
  'linked-hosts': scene(
    'Settings with two linked hosts: this computer signed one in to its Example sign-in, which kept its own model for new threads, and could not sign the other in.',
    {
      rows,
      snapshot,
      selected: finishedFix,
      settingsPage: 'hosts',
      backend: {
        ...recorded.backend,
        ssh_hosts: { hosts: [] },
        hosts: {
          self: recorded.backend.hosts.self,
          hosts: [
            { id: 'vm-host', name: 'vm-1', state: 'connected', rttMs: 38, synced: true },
            { id: 'desk-host', name: 'desk', state: 'connected', rttMs: 12, synced: true },
          ],
          config: {
            defaultHost: '',
            hosts: [
              { name: 'vm-1', workspace: '/home/sam/code', command: [] },
              { name: 'desk', workspace: '', command: [] },
            ],
          },
        },
        linked_sign_ins: {
          hosts: {
            'vm-host': {
              example: {
                label: 'Example',
                given: {
                  kind: 'signed_in',
                  kept: {
                    model: 'gpt-5.5 (OpenAI)',
                    command: 'river-pilot-daemon sign-in default example',
                    shares: true,
                  },
                  at: '2026-11-25T00:00:00Z',
                },
              },
            },
            'desk-host': {
              example: {
                label: 'Example',
                given: {
                  kind: 'failed',
                  detail: 'Example refused to sign in another computer: the account is blocked',
                  at: '2026-11-25T00:00:00Z',
                },
              },
            },
          },
        },
      },
    },
  ),
  'signed-in-by-host': scene(
    'Settings on a host another computer signed in to its Example sign-in, which says which.',
    {
      rows,
      snapshot: {
        ...snapshot,
        config: {
          ...snapshot.config,
          providers: [
            {
              id: 'example',
              name: 'Example',
              api: 'responses',
              baseUrl: 'https://models.example.com/v1',
              auth: 'bearer',
              credential: 'session:example',
            },
            ...snapshot.config.providers,
          ],
          signIns: {
            example: {
              name: 'Example',
              issuer: 'https://auth.example.com',
              clientId: 'river-pilot',
            },
          },
        },
      },
      selected: finishedFix,
      settingsPage: 'endpoints',
      commands: {
        sign_in_status: {
          signedIn: true,
          ready: true,
          requiresReauth: false,
          email: null,
          plan: null,
          pending: false,
          error: null,
          codeSignIn: false,
          awaitingCode: false,
          signedInBy: 'MacBook Pro',
        },
      },
    },
  ),
  themes: scene(
    "Settings with the user's own themes: two that load, one of them faint, and two files that are not themes. Add &palette=user:dusk.json to wear one.",
    {
      rows,
      snapshot,
      selected: finishedFix,
      settingsPage: 'appearance',
      commands: { user_themes: userThemes },
    },
  ),
  'approval-thread': scene(
    'An approval says which setting asks and offers to allow it for the thread, which already edits files without asking.',
    {
      ...stationWaits([
        ...station,
        ...approvals.map((item) => ({
          ...item,
          request: { ...item.request!, reason: reasons[item.id] },
        })),
      ]),
      ...stationAllows(['edits']),
      backend: grantingDaemon,
    },
  ),
  'first-run': scene(
    'A new install with automatic workspace setup and sessions available to import.',
    {
      ...none,
      commands: { prepare_default_workspace: `${snapshot.home}/River Pilot` },
      snapshot: {
        ...snapshot,
        config: { ...snapshot.config, defaultWorkspace: '' },
        threads: [],
        welcome: { threadId: null, dismissed: false },
      },
    },
  ),
  connect: scene('Provider setup before choosing a theme.', {
    ...none,
    snapshot: { ...snapshot, threads: [], welcome: { threadId: null, dismissed: false } },
  }),
  'connect-choice': scene(
    "Setup's Connect step with nothing set up: a first-run sign-in beside your own providers, and no provider that answers.",
    {
      ...none,
      snapshot: {
        ...snapshot,
        config: { ...snapshot.config, providers: [], signIns: {} },
        threads: [],
        welcome: { threadId: null, dismissed: false },
      },
      backend: {
        ...recorded.backend,
        welcome_connectivity: {
          __error: 'No provider is ready. default: No model provider is configured',
        },
        provider_presets: [
          {
            id: 'example',
            name: 'Example',
            description:
              'The models Example serves, with your Example account. Signing in is optional.',
            connect: 'sign-in',
            signIn: 'example',
            firstRun: true,
            offer: {
              badge: 'Launch offer',
              title: 'Free tokens',
              text: 'Sign in with an Example account and use its models at no cost. Limits apply.',
              ground: ['#0a1433', '#183584', '#1f4196'],
              mark: ['#ffffff', '#f0f4ff', '#e3ebff'],
              headline: ['Free tokens'],
              tagline: 'Use the latest models',
              models: [
                { name: 'Model One', free: true },
                { name: 'Model Two', free: true },
                { name: 'Model Three' },
              ],
            },
            // A neutral mark of the lab's own, two rounded bars, for the offer's pattern.
            icon: 'M3 6.5A2.5 2.5 0 0 1 5.5 4h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 6.5ZM3 17.5A2.5 2.5 0 0 1 5.5 15h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 17.5Z',
            default: true,
            order: 5,
            oauth: { name: 'Example', issuer: 'https://auth.example.com', clientId: 'river-pilot' },
            providers: [
              {
                id: 'example',
                name: 'Example',
                api: 'responses',
                baseUrl: 'https://models.example.com/v1',
                auth: 'bearer',
                credential: 'session:example',
              },
            ],
          },
          // An account to sign in to beside its vendor's key, so its button offers both ways.
          {
            id: 'chatgpt',
            name: 'ChatGPT',
            description: 'OpenAI’s models on your ChatGPT plan. Sign in with your ChatGPT account.',
            connect: 'sign-in',
            signIn: 'chatgpt-lab',
            default: false,
            order: 10,
            oauth: { name: 'ChatGPT', issuer: 'https://auth.example.com', clientId: 'river-pilot' },
            providers: [
              {
                id: 'chatgpt',
                name: 'ChatGPT',
                api: 'responses',
                baseUrl: 'https://chat.example.com/v1',
                auth: 'bearer',
                credential: 'session:chatgpt-lab',
              },
            ],
          },
          ...recorded.backend.provider_presets,
        ],
      },
    },
  ),
  'connect-offer': connectOffer(
    "Setup's Connect step on a fresh install: the sign-in's offer in its card, a button each for the providers to add, and Set up later.",
    false,
  ),
  'connect-added': connectOffer(
    "Setup's Connect step with two providers added and more to add: the sign-in's offer in its card, a server found running, a key in the environment, and Continue.",
    true,
  ),
  'task-list': scene(
    'A reply that tracks its work as a task list: done, under way, and still to do.',
    {
      ...stationWaits([
        ...station,
        {
          id: 'lab-task-list',
          threadId: stationWork ?? '',
          kind: 'assistant',
          state: 'complete',
          at: station.at(-1)?.at,
          text: [
            'Where things stand:',
            '',
            '- [x] Find why the third station failed validation',
            '- [x] Fix `formatDuration` and add a test',
            '- [/] Rerun the suite',
            '- [ ] Update the README',
          ].join('\n'),
        },
      ]),
    },
  ),
  images: scene(
    'A reply with three images to enlarge: a wide sheet of fine print to zoom into, a small picture, and an animation.',
    {
      ...stationWaits([
        ...station,
        {
          id: 'lab-images',
          threadId: stationWork ?? '',
          kind: 'assistant',
          state: 'complete',
          at: station.at(-1)?.at,
          text: imagesReply,
        },
      ]),
    },
  ),
  'document-reader': scene(
    'A multi-turn peer thread whose earlier reply stays folded while its latest architecture report opens on the canvas with full-width tables and a unified Document Reader.',
    {
      rows,
      commands: { list_workspace_files: composer.files },
      snapshot: {
        ...snapshot,
        config: { ...snapshot.config, chatTables: { fullWidth: true } },
      },
      selected: stationWork ?? '',
      transcripts: {
        [stationWork ?? '']: {
          ...transcripts[stationWork ?? ''],
          items: [
            {
              id: 'lab-doc-req-1',
              threadId: stationWork ?? '',
              kind: 'user',
              state: 'complete',
              from: finishedFix ?? '',
              at: '2026-12-07T14:05:00Z',
              text: 'Survey the local sync and distributed cache planes and send a quick checkpoint first.',
              message: {
                type: 'request',
                from: finishedFix ?? '',
                text: 'Survey the local sync and distributed cache planes and send a quick checkpoint first.',
              },
            },
            {
              id: 'lab-doc-reply-1',
              threadId: stationWork ?? '',
              kind: 'assistant',
              state: 'complete',
              to: finishedFix ?? '',
              at: '2026-12-07T14:09:00Z',
              text: 'Initial audit complete — mapped both storage modules and benchmark baselines. Writing the full architecture comparison next.',
            },
            {
              id: 'lab-doc-req-2',
              threadId: stationWork ?? '',
              kind: 'user',
              state: 'complete',
              from: finishedFix ?? '',
              at: '2026-12-07T14:11:00Z',
              text: 'Send the full comparison report with migration tradeoffs.',
              message: {
                type: 'request',
                from: finishedFix ?? '',
                text: 'Send the full comparison report with migration tradeoffs.',
              },
            },
            {
              id: 'lab-doc-reply-2',
              threadId: stationWork ?? '',
              kind: 'assistant',
              state: 'complete',
              to: finishedFix ?? '',
              at: '2026-12-07T14:22:00Z',
              text: [
                '*(Read-only exploration grounded on `origin/main` at `9b41e20`; no files were edited.)*',
                '',
                '---',
                '',
                '## 1. Current Architecture Comparison',
                '',
                'Today, **Local Sync** (client workspace plane) and **Distributed Cache** (multi-region API plane) operate as separate pipelines across persistence, invalidation, and replication:',
                '',
                '| Dimension | `crates/cache-local` + `sync-relay` | `crates/cache-distributed` + `edge-router` | Notes & Latency Target |',
                '| --- | --- | --- | --- |',
                '| **Workloads** | Desktop clients, offline workspaces, fast local search indexes | Public API (`api.example.dev`), batch workers, multi-region reads | Separate burst envelopes |',
                '| **Persistence** | Embedded SQLite WAL with encrypted local snapshot ring | Replicated PostgreSQL pool with write-ahead change stream | Independent retention policies |',
                '| **Invalidation** | Cursor-based peer delta feed over persistent WebSocket | Epoch-versioned pub/sub fanout with 50ms lease TTL | Converge on shared cursor epoch |',
                '| **Failure mode** | Stale read until reconnect; local edits queue safely | Read-through fallback to origin with bounded retry budget | Zero cross-plane blast radius |',
                '',
                '> **Key takeaway:** Unifying cursor metadata lets both planes share one invalidation log without coupling offline client writes to regional consensus.',
                '',
                '## 2. Persistence & Replication Model',
                '',
                '### 2.1 Shared Cursor Envelope',
                '',
                'Each write emits a monotonic `(epoch, seq)` watermark stored alongside the local WAL frame and replicated to edge routers in micro-batches.',
                '',
                '## 3. Rollout Strategy',
                '',
                '- Dual-emit cursor envelopes behind a read-only verification flag.',
                '- Compare invalidation lag histograms across both planes for 48 hours.',
                '- Cut over edge readers incrementally by region with instant fallback.',
                '',
                '## 4. Open Tradeoffs',
                '',
                '1. **Compaction cadence:** Shorter ring windows cut disk footprint but force full snapshots after long offline gaps.',
                '2. **Schema evolution:** Keep envelope headers additive so older desktop clients ignore unknown metadata keys.',
              ].join('\n'),
            },
          ],
        },
      },
    },
  ),
  'live-run': scene(
    'A turn still under way: each finished step on one line, the latest thought, and the chip for a tool it waits on.',
    {
      ...running(stationWork ?? '', {
        runningTools: liveSteps
          .filter((item) => item.kind === 'tool')
          .slice(-1)
          .map((item) => item.id),
        waitingOnTools: true,
      }),
      transcripts: { [stationWork ?? '']: { ...transcripts[stationWork ?? ''], items: liveSteps } },
    },
  ),
  composer: {
    ...composing,
    commands: { ...composing.commands, list_workspace_files: composer.files },
    threads: {
      ...composing.threads,
      '': { ...reads[''], plan: composer.plan },
      [planned]: {
        ...reads[planned],
        details: { ...(reads[planned].details as object), artifacts: [composer.plan] },
      },
    },
  },
  notices: withViews(
    scene(
      'One thread per notice: waiting on two threads (open), sleeping, disconnected, retired.',
      {
        ...withTitled({
          [welcome.title]: { status: 'delegating' },
          [fix.title]: {
            sleep: {
              until: '2030-01-15T09:00:00Z',
              reminder: 'Check whether the rounding fix has merged.',
              pending: false,
            },
          },
          [explain.title]: { status: 'disconnected' },
          [stationThread.title]: { placement: 'retired' },
        }),
        selected: welcome.id,
      },
    ),
    { closable: [], outstandingRequests: waitingOn },
  ),
  reminder: reminded('One reminder above a thread, with bold, code and a link.', [
    'Check the **release build** and the [crash report](https://example.com/crashes/118) before `main` is frozen at 18:00',
  ]),
  reminders: reminded('Three reminders above a thread: one short, one with a list, one long.', [
    '**Ask again** about the yearly price: see `src/format.js`',
    'Before the release:\n\n1. Run the tests on a phone\n2. Read the [crash report](https://example.com/crashes/118)\n\n| Page | Errors |\n| --- | --- |\n| Home | 2 |',
    'Look at [tidewatch#482](https://github.com/example/tidewatch/pull/482) once its tests are green. If the station list still flickers, compare it with the build from Monday, and write down which **browser and window size** you used',
  ]),
  empty: scene('No threads, after the welcome is dismissed.', {
    ...none,
    snapshot: { ...snapshot, threads: [] },
  }),
  history: {
    ...scene('A week of results by day, with Up next and the summary preview.', {
      rows,
      snapshot,
      selected: finishedFix,
    }),
    threads: {
      ...recorded.threads,
      '': { ...recorded.threads[''], activity: historyReport(snapshot.threads) },
    },
    destination: 'history',
  },
  'new-thread': scene('A thread nobody has written in yet. It offers three starters.', {
    rows,
    snapshot,
    selected: first.id,
    unwritten: [first.id],
  }),
  'model-sharing': scene(
    'The model menu asking for the data sharing free models need: open it (⌘/) and pick one of Example’s free models. Apply waits for the box. Example’s other models each have an offer of their own.',
    {
      rows,
      snapshot: {
        ...snapshot,
        config: {
          ...snapshot.config,
          providers: [
            ...snapshot.config.providers,
            {
              id: 'example',
              name: 'Example',
              preset: 'example',
              api: 'responses',
              baseUrl: 'https://models.example.com/v1',
              auth: 'bearer',
              credential: 'session:example',
            },
          ],
        },
      },
      selected: first.id,
      unwritten: [first.id],
      backend: {
        ...recorded.backend,
        models: {
          ...recorded.backend.models,
          models: [
            ...['claude-opus-5-6', 'gpt-6.3-astra', 'gemini-4-neon', 'kimi-3.1-pro'].map(
              (model) => ({
                api: 'responses',
                endpoint: 'example',
                id: `example/${model}`,
                model,
                provider: 'example',
                providerName: 'Example',
              }),
            ),
            ...exampleOffers.map(([model, offer]) => ({
              api: 'responses',
              efforts: ['low', 'medium', 'high'],
              endpoint: 'example',
              id: `example/${model}`,
              model,
              provider: 'example',
              providerName: 'Example',
              offer,
            })),
            ...recorded.backend.models.models,
          ],
        },
        provider_sharing: { accounts: ['example'], offers: [exampleSharing] },
        provider_sharing_set: {
          offer: { ...exampleSharing, enabled: true, asked: true, revision: 1 },
          changed: false,
        },
        provider_presets: [
          {
            id: 'example',
            name: 'Example',
            description: 'The models Example serves, with your Example account.',
            connect: 'sign-in',
            signIn: 'example',
            offer: {
              badge: 'Launch offer',
              title: 'Free model access',
              text: 'Sign up and use free models at no cost. Limits apply.',
              ground: ['#0a1433', '#183584', '#1f4196'],
              mark: ['#ffffff', '#f0f4ff', '#e3ebff'],
            },
            icon: 'M3 6.5A2.5 2.5 0 0 1 5.5 4h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 6.5ZM3 17.5A2.5 2.5 0 0 1 5.5 15h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 17.5Z',
            default: false,
            order: 5,
            providers: [],
          },
          ...recorded.backend.provider_presets,
        ],
      },
    },
  ),
  'account-blocked': scene(
    'Settings for a sign-in whose account is blocked, and, once it closes, the card that says so.',
    {
      rows,
      snapshot: {
        ...snapshot,
        notices: [
          {
            id: 'blocked',
            title: 'Your Example account is blocked',
            text: 'River Pilot can’t use it. If you think this is a mistake, submit an appeal.',
            url: 'https://example.com/appeal',
            urlLabel: 'Submit an appeal',
          },
        ],
        config: {
          ...snapshot.config,
          providers: [
            {
              id: 'example',
              name: 'Example',
              api: 'responses',
              baseUrl: 'https://models.example.com/v1',
              auth: 'bearer',
              credential: 'session:example',
            },
            ...snapshot.config.providers,
          ],
          signIns: {
            example: {
              name: 'Example',
              issuer: 'https://auth.example.com',
              clientId: 'river-pilot',
            },
          },
        },
      },
      selected: finishedFix,
      settingsPage: 'endpoints',
      commands: {
        sign_in_status: {
          signedIn: true,
          ready: false,
          requiresReauth: true,
          appealUrl: 'https://example.com/appeal',
          email: null,
          plan: null,
          pending: false,
          error: 'Your Example account is blocked.',
          codeSignIn: false,
          awaitingCode: false,
        },
      },
    },
  ),
  'usage-limits': scene(
    'A signed-in provider with rolling 5-hour and weekly usage limit meters in the status bar and Settings → Providers.',
    {
      rows,
      snapshot: {
        ...snapshot,
        config: {
          ...snapshot.config,
          providers: [
            {
              id: 'example',
              name: 'Example',
              preset: 'example',
              api: 'responses',
              baseUrl: 'https://models.example.com/v1',
              auth: 'bearer',
              credential: 'session:example',
            },
            ...snapshot.config.providers,
          ],
          signIns: {
            example: {
              name: 'Example',
              issuer: 'https://auth.example.com',
              clientId: 'river-pilot',
            },
          },
        },
      },
      selected: finishedFix,
      commands: {
        sign_in_status: {
          signedIn: true,
          ready: true,
          requiresReauth: false,
          email: 'sam@example.com',
          plan: null,
          pending: false,
          error: null,
          codeSignIn: false,
          awaitingCode: false,
        },
      },
      backend: {
        ...recorded.backend,
        model_route: {
          provider: 'example',
          providerName: 'Example',
          groupName: 'Example',
          model: 'kimi-3.1-pro',
          baseUrl: 'https://models.example.com/v1',
          api: 'Responses',
          auth: 'session:example',
          account: 'example',
        },
        provider_limits: {
          accounts: ['example'],
          limits: [
            {
              account: 'example',
              name: 'Example',
              signIn: 1,
              windows: [
                {
                  id: 'five_hour',
                  label: '5-hour',
                  usedPercent: 28,
                  remainingPercent: 72,
                  resetsAt: new Date(Date.now() + (3 * 60 + 12) * 60_000).toISOString(),
                  windowSeconds: 18_000,
                },
                {
                  id: 'seven_day',
                  label: 'Weekly',
                  usedPercent: 16,
                  remainingPercent: 84,
                  resetsAt: new Date(Date.now() + (4 * 24 + 6) * 3_600_000).toISOString(),
                  windowSeconds: 604_800,
                },
              ],
              checkedAt: new Date().toISOString(),
            },
          ],
        },
      },
    },
  ),
  referral: referralScene(
    'An invite for a free account: the chip beside the model, its popover, and the bonus in the status bar’s usage limits.',
    {},
  ),
  'referral-paid': referralScene(
    'An invite for a paid account, which says only what the friend gets.',
    { paid: true },
  ),
  'referral-limit': referralScene(
    'A turn that failed on a reached usage limit, with the invite on its card.',
    { reached: true },
  ),
  'referral-settings': referralScene('Settings → Providers with an account’s invite on its page.', {
    page: 'endpoints',
  }),
  providers: providersScene(
    'Settings → Providers with one of each kind: an account with limits and credit, keys, and a server on this machine, with threads on them.',
    'connected',
  ),
  'providers-attention': providersScene(
    'Settings → Providers when most of them need something: a sign-in that ran out, a key that is not set, a server that is not running.',
    'attention',
  ),
  'providers-empty': providersScene('Settings → Providers before any provider is set up.', 'empty'),
  'add-provider': scene(
    '"Add provider" on a host that checks providers: a server found running, a key in the environment, keys known by how they start.',
    {
      rows,
      snapshot: {
        ...snapshot,
        config: {
          ...snapshot.config,
          providers: snapshot.config.providers.filter((provider) => provider.id !== 'google'),
        },
      },
      selected: finishedFix,
      settingsPage: 'endpoints',
      backend: {
        ...recorded.backend,
        attach: {
          ...recorded.backend.attach,
          daemon: {
            ...recorded.backend.attach.daemon,
            capabilities: [...recorded.backend.attach.daemon.capabilities, 'check_provider'],
          },
        },
        check_provider: checkedProvider,
        provider_presets: [
          {
            id: 'example',
            name: 'Example',
            description: 'The models Example serves, with your Example account.',
            connect: 'sign-in',
            signIn: 'example',
            oauth: { name: 'Example', issuer: 'https://auth.example.com', clientId: 'river-pilot' },
            // A neutral mark of the lab's own, two rounded bars.
            icon: 'M3 6.5A2.5 2.5 0 0 1 5.5 4h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 6.5ZM3 17.5A2.5 2.5 0 0 1 5.5 15h13a2.5 2.5 0 0 1 0 5h-13A2.5 2.5 0 0 1 3 17.5Z',
            default: false,
            order: 5,
            providers: [
              {
                id: 'example',
                name: 'Example',
                api: 'responses',
                baseUrl: 'https://models.example.com/v1',
                auth: 'bearer',
                credential: 'session:example',
              },
            ],
          },
          ...recorded.backend.provider_presets.map((preset) => ({
            ...preset,
            keyPrefixes: keyPrefixes[preset.id],
            keyInEnvironment: preset.id === 'google',
            recommendedModel: preset.id === 'openrouter' ? 'auto-code' : undefined,
          })),
        ],
      },
    },
  ),
  billing: billingSettings(
    'Settings → Providers with prepaid credits, a monthly limit, automatic reload and a refund to ask for.',
    billingScenes.inUse,
  ),
  'billing-new': billingSettings(
    'Settings → Providers for an account that has never bought credits: only a way to add some.',
    billingScenes.neverBought,
  ),
  'billing-limit': billingSettings(
    'Settings → Providers with the monthly limit reached, so automatic reload waits.',
    billingScenes.limitReached,
  ),
  'billing-reload': billingSettings(
    'Settings → Providers with a saved card and automatic reload off. Turn it on to read the terms.',
    billingScenes.readyToTurnOn,
  ),
  'billing-sold': billingSettings(
    'Settings → Providers where credits and plans are sold.',
    billingScenes.sold,
  ),
  'billing-not-sold': billingSettings(
    'Settings → Providers where the service does not sell credits or plans.',
    billingScenes.notSold,
  ),
  'billing-plans': billingSettings(
    'Settings → Providers with plans to upgrade to, and what each means for recording conversations.',
    billingScenes.plansToBuy,
  ),
  'billing-paid': billingSettings(
    'Settings → Providers on a paid plan that records nothing, with others to switch to.',
    billingScenes.onPro,
  ),
  'billing-paid-sharing': billingSettings(
    'Settings → Providers on a paid plan that records nothing unless sharing is turned back on.',
    billingScenes.onPlus,
  ),
  'model-menu-empty': {
    ...scene('The model menu when the only provider is a signed-in account that lists no models.', {
      rows,
      snapshot: {
        ...snapshot,
        config: {
          ...snapshot.config,
          providers: [
            {
              id: 'example',
              name: 'Example',
              preset: 'example',
              api: 'responses',
              baseUrl: 'https://models.example.com/v1',
              auth: 'bearer',
              credential: 'session:example',
            },
          ],
        },
      },
      selected: first.id,
      unwritten: [first.id],
      backend: {
        ...recorded.backend,
        models: { models: [], errors: [], unavailable: [], providers: ['example'] },
      },
    }),
    runs: 'model_palette',
  },
  palette: {
    ...opened,
    about: 'The command palette, open over a finished fix. Type to filter; Tab narrows.',
    commands: { ...opened.commands, list_workspace_files: palette.files },
    runs: 'command_palette',
  },
} satisfies Record<string, Scene>;

export type SceneName = keyof typeof scenes;
