/**
 * Usage analytics, as the window reports them: which page it shows and which
 * command was run. The host owns the rest (`src-tauri/src/usage.rs`): the
 * project, the install id, the switch in Settings → Privacy, the sending, and
 * the events for what it does itself (a message sent, a thread started, a
 * question or approval answered).
 *
 * An event carries only words from `usageAllowlist.json`. The host reads
 * each into a type that holds nothing else, so a title, text, path or id
 * could not be sent even if one were passed here.
 */
import { useEffect, useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { Destination } from './destinations';
import { isPassedOnKey, isSentAction, KEY_ACTIONS, openPlace } from './keys';
import type { Location } from './navigation';
import type { SettingsPage } from './Settings';
import type { KeyAction } from './types';
import type { WorkspaceTab } from './workspace';

/** How a command was run: by its shortcut, or from a menu or the command palette. */
export const VIAS = ['key', 'menu'] as const;
/** What a row of the command palette was. */
export const PALETTE_KINDS = ['command', 'thread', 'setting', 'file'] as const;

/** The steps of first-run setup. */
export const SETUP_STEPS = ['folder', 'appearance', 'connect', 'first_thread'] as const;
/** How first-run setup ended. */
export const SETUP_ENDS = ['first_thread', 'import', 'later'] as const;
/** What setup's Connect step was answered with. */
export const CONNECT_CHOICES = ['sign_in', 'own_provider'] as const;
/** How a provider connects, never which. */
export const PROVIDER_KINDS = ['key', 'sign-in', 'local', 'custom'] as const;
/** What brought the window to a thread from outside it. */
export const OPENED_FROM = ['notification', 'tray'] as const;

/** The commands that are reported: those of the app and its menus, not typing ones. */
export const REPORTED_COMMANDS: readonly KeyAction[] = KEY_ACTIONS.filter(
  ([, { scope }]) => scope === 'app' || scope === 'menu',
).map(([action]) => action);

export type WindowEvent =
  | { event: 'app_foregrounded' }
  | { event: 'view_opened'; pane: 'main'; view: Destination }
  | { event: 'view_opened'; pane: 'workspace'; view: WorkspaceTab['kind'] }
  | { event: 'view_opened'; pane: 'settings'; view: SettingsPage }
  | { event: 'command_run'; command: KeyAction; via: (typeof VIAS)[number] }
  | { event: 'palette_picked'; kind: (typeof PALETTE_KINDS)[number] }
  | { event: 'setup_step_shown'; step: (typeof SETUP_STEPS)[number] }
  | { event: 'setup_finished'; how: (typeof SETUP_ENDS)[number] }
  | { event: 'setup_connect_chosen'; choice: (typeof CONNECT_CHOICES)[number] }
  | { event: 'provider_added'; kind: (typeof PROVIDER_KINDS)[number] }
  | { event: 'sessions_imported'; imported: number; failed: number }
  | { event: 'search_result_opened' }
  | { event: 'suggestion_accepted' }
  | { event: 'thread_opened_from'; from: (typeof OPENED_FROM)[number] }
  // The thread's model reference: the host keeps only a built-in provider's public names.
  | {
      event: 'model_used';
      /**
       * The thread's model reference and the address its provider is set to on the thread's
       * host: the host names a model only for a built-in provider at its own address.
       */
      model: { reference: string; baseUrl: string };
    };

/**
 * The host's word on usage analytics: whether this build reports at all,
 * whether they are on, and whether the first-launch card was answered
 * (until it is, nothing is sent).
 */
export interface UsageState {
  available: boolean;
  on: boolean;
  asked: boolean;
}

/**
 * The usage choice the first-launch card offers: only in a build that
 * reports, and only until the card has asked; then as the switch stands.
 */
export function promptUsage(state: UsageState | undefined): boolean | undefined {
  return state?.available && !state.asked ? state.on : undefined;
}

/** Asks the host, answering as a promise even where there is no host to ask. */
function host<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return Promise.resolve(invoke<T>(command, args));
  } catch (error) {
    return Promise.reject(error instanceof Error ? error : new Error(String(error)));
  }
}

/**
 * Hands `event` to the host and returns at once. A failure goes to the debug
 * log: nothing the user does waits on usage analytics or hears of them.
 */
export function track(event: WindowEvent) {
  void host('usage_track', { event }).catch((error: unknown) =>
    console.debug('usage analytics', error),
  );
}

/** Reports a command run by its shortcut or from a menu; typing commands are not reported. */
export function trackCommand(command: KeyAction, via: (typeof VIAS)[number]) {
  if (REPORTED_COMMANDS.includes(command)) track({ event: 'command_run', command, via });
}

/** How `asked` ran a command: a pressed shortcut, or a menu or the palette (which send it). */
export function ranVia(asked: KeyboardEvent | 'menu'): (typeof VIAS)[number] {
  if (asked === 'menu') return 'menu';
  return isSentAction(asked) && !isPassedOnKey(asked) ? 'menu' : 'key';
}

/**
 * `openPlace` for `command`, reported only where it opened: a place that shows already
 * changes nothing, and a press that changes nothing is not a command run.
 */
export function openCounted(
  command: KeyAction,
  asked: KeyboardEvent | 'menu',
  showing: boolean,
  open: () => boolean | void,
): boolean {
  const opened = openPlace(asked, showing, open);
  if (opened) trackCommand(command, ranVia(asked));
  return opened;
}

/** Reports a destination or a kind of workspace tab when the window moves to another one. */
export function trackViews(navigation: {
  getState(): { current: { location: Location } };
  subscribe(listener: () => void): () => void;
}) {
  let { destination, document } = navigation.getState().current.location;
  return navigation.subscribe(() => {
    const next = navigation.getState().current.location;
    if (next.destination && next.destination !== destination)
      track({ event: 'view_opened', pane: 'main', view: next.destination });
    if (next.document && next.document.kind !== document?.kind)
      track({ event: 'view_opened', pane: 'workspace', view: next.document.kind });
    ({ destination, document } = next);
  });
}

/** How long the window must have been behind another app for coming back to count. */
const AWAY_MS = 60_000;

/** Reports the window coming to the front after at least a minute behind another app. */
export function trackForeground(target: Window = window) {
  let left: number | null = null;
  const blur = () => {
    left = Date.now();
  };
  const focus = () => {
    if (left !== null && Date.now() - left >= AWAY_MS) track({ event: 'app_foregrounded' });
    left = null;
  };
  target.addEventListener('blur', blur);
  target.addEventListener('focus', focus);
  return () => {
    target.removeEventListener('blur', blur);
    target.removeEventListener('focus', focus);
  };
}

/** Absent from a host that has no usage analytics to speak of. */
export const usageState = () => host<UsageState | undefined>('usage_state');
/**
 * The user's choice, from Settings → Privacy or, with `prompt`, the first-launch card,
 * whose answer the host drops where the choice was already made.
 */
export const setUsage = (on: boolean, prompt: boolean) =>
  host<UsageState | undefined>('usage_set', { on, prompt });

/**
 * The host's word as this window last heard it, shared by the first-launch
 * card and the switch in Settings → Privacy so neither answers from a copy
 * the other has since changed.
 */
let heard: UsageState | undefined;
const hearers = new Set<() => void>();
function hear(state: UsageState | undefined) {
  heard = state;
  for (const each of hearers) each();
}
const listen = (hearer: () => void) => {
  hearers.add(hearer);
  return () => void hearers.delete(hearer);
};

/** Asks the host again and shares its answer. */
export async function refreshUsage(): Promise<UsageState | undefined> {
  const state = await usageState();
  hear(state);
  return state;
}

/**
 * The host's word on usage analytics, asked again whenever something that
 * shows it appears: absent until it answers, and from a host with none.
 */
export function useUsageState(): UsageState | undefined {
  useEffect(() => {
    refreshUsage().catch((error: unknown) => console.debug('usage analytics', error));
  }, []);
  return useSyncExternalStore(
    listen,
    () => heard,
    // Nothing is heard where there is no host to ask.
    () => undefined,
  );
}

/**
 * Saves the user's choice and shares what the host kept. It rejects when the
 * host could not keep it, after sharing what the host says stands instead.
 */
export async function chooseUsage(on: boolean, prompt = false): Promise<void> {
  // Shown at once; the host's answer is what stays.
  if (heard) hear({ ...heard, on, asked: true });
  try {
    hear(await setUsage(on, prompt));
  } catch (error) {
    await refreshUsage().catch(() => hear(undefined));
    throw error;
  }
}

/**
 * The first-launch card's answer. The host is asked first: if the choice was
 * already made, in Settings → Privacy or another window, that stands and the
 * card writes nothing.
 */
export async function answerUsagePrompt(on: boolean): Promise<void> {
  const now = await refreshUsage();
  if (!now?.available || now.asked) return;
  await chooseUsage(on, true);
}

/** Forgets what this window heard, between tests. */
export function resetUsageStateForTest() {
  heard = undefined;
}

/** A full reset went through: the host starts over under a new install id. */
export const resetUsage = () => host<void>('usage_reset');
