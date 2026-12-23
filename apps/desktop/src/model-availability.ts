import { useCallback, useEffect, useSyncExternalStore } from 'react';
import { backend } from './api';
import { isLinkError } from './linkError';
import { useAsksHost, useLoadedModels, useModelChanges } from './model-catalog';
import { report } from './report';
import type { Config } from './types';

/**
 * Whether a provider here serves a model (`model_availability` in
 * crates/core/src/session.rs): `available` is null while a provider that
 * might could not be listed, waits for its key or sign-in, or may serve a
 * model it does not list. When it is false, `reason` says why, `waiting`
 * names the sign-ins providers wait for, and `default` is the model new
 * threads take, while a provider serves that one.
 */
export interface Availability {
  available: boolean | null;
  reason?: string;
  /** The sign-ins providers wait for, by name. */
  waiting?: string[];
  /** Its blocked accounts, by name, and where to appeal: none waits for a sign-in. */
  blocked?: { label: string; appealUrl: string }[];
  default?: string | null;
}

/**
 * The newest answer for each model, provider list and default, shared by
 * every view of it, so a thread shows it again at once.
 */
const answers = new Map<string, Availability>();
/** The newest question asked for each key: an older one's answer is out of date. */
const newest = new Map<string, number>();
const listeners = new Set<() => void>();
let asked = 0;

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/**
 * Asks the host about `model` for `key`, keeping only the newest question's
 * answer: this window's daemon, or the linked host `host` names. Resolves
 * with this question's answer, or undefined when the host could not say.
 */
function ask(key: string, model: string, host: string | undefined) {
  const ticket = ++asked;
  newest.set(key, ticket);
  return backend<Availability>('model_availability', host ? { model, host } : { model }).then(
    (value) => {
      // A later question, as after a sign-in, may have been answered first.
      if (newest.get(key) === ticket) {
        answers.set(key, value);
        for (const listener of listeners) listener();
      }
      return value;
    },
    (error: unknown) => {
      // A dead link is not an answer: keep the last one; the host chip
      // already says the host is away.
      if (!isLinkError(error)) void report(error);
      return undefined;
    },
  );
}

/**
 * An answer's key: the model, and the host that answers. This computer's
 * answer names its default too, the model offered in a model's place; a
 * linked host's are its own, and this window's say nothing of them.
 */
function keyOf(config: Config, model: string, host: string | undefined) {
  return host
    ? JSON.stringify([model, host])
    : JSON.stringify([model, config.providers, config.defaultModel]);
}

/**
 * Asks the host now whether it serves `model`, past the answer it last gave,
 * as Send does before it holds a message back on that answer: the host's
 * sign-ins or providers may have changed since, there or here. Resolves
 * with the fresh answer, or undefined while the host cannot say.
 */
export function askModelAvailability(
  config: Config,
  model: string,
  host?: string,
): Promise<Availability | undefined> {
  return ask(keyOf(config, model, host), model, host);
}

/**
 * Whether the host serves `model`, asked while `enabled` and again whenever
 * the loaded model list or a sign-in changes. The host is this window's
 * daemon, or the linked host `host` names, which runs the thread: its
 * providers, not this computer's, say. Unknown until the host answers, and
 * while it cannot, as while this window's daemon cannot ask a linked host.
 */
export function useModelAvailability(
  config: Config,
  model: string,
  enabled: boolean,
  host?: string,
): Availability | undefined {
  const list = useLoadedModels(config, host);
  // That host's sign-ins and settings: this computer's, or a linked host's
  // own, as it reports them over its link.
  const changes = useModelChanges(host);
  const reachable = useAsksHost(host) === true;
  const asks = enabled && !!model && reachable;
  const key = keyOf(config, model, host);
  useEffect(() => {
    if (asks) void ask(key, model, host);
    // Asked again when the list changes or the host's sign-ins or settings
    // do: either may have made the model served.
  }, [asks, key, model, host, list, changes]);
  const read = useCallback(() => answers.get(key), [key]);
  const answer = useSyncExternalStore(subscribe, read, read);
  return asks ? answer : undefined;
}
