import { backend } from './api';
import type { ProviderConfig } from './types';

/** What the user can do about a provider that could not list its models. */
export type Problem = 'key' | 'env' | 'url' | 'network' | 'sign-in' | 'other';

/**
 * What an error listing a provider's models says the user can fix, by the
 * words the host's listing uses (`crates/core/src/providers.rs`, `fetch`,
 * and `river_pilot_harness::auth`): a key refused or not found, an address with
 * no model list, a server out of reach, an account to sign in to.
 */
export function problemOf(error: string): Problem {
  const text = error.toLowerCase();
  if (/is not set in the environment/.test(text)) return 'env';
  if (/sign in to |no sign-in named|account is not available/.test(text)) return 'sign-in';
  if (
    /http 40[13]\b/.test(text) ||
    /api key|api_key|reading the api key|unauthenticated|permission_denied/.test(text)
  )
    return 'key';
  if (
    /http 40[45]\b|decoding model list|no data array|is not a url|must be an http|invalid endpoint url|builder error|relative url/.test(
      text,
    )
  )
    return 'url';
  if (
    /request to models failed|timed out|error sending request|connection refused|dns error|failed to lookup/.test(
      text,
    )
  )
    return 'network';
  return 'other';
}

/** The environment variable an unset-key error names. */
function variableIn(error: string): string {
  return /([A-Z][A-Z0-9_]*) is not set in the environment/.exec(error)?.[1] ?? 'The variable';
}

/** The host and port of `url`, as a person names a server; `url` itself if it is none. */
export function hostOf(url: string): string {
  try {
    return new URL(url).host || url;
  } catch {
    return url;
  }
}

/** One sentence for an error listing `provider`'s models, saying what to do. */
export function problemText(
  error: string,
  provider: { name: string; baseUrl: string; local?: boolean },
): string {
  switch (problemOf(error)) {
    case 'env':
      return `${variableIn(error)} isn’t set in the environment River Pilot started from. Paste the key instead, or set the variable and restart River Pilot.`;
    case 'key':
      return 'The key wasn’t accepted. Check that you copied all of it.';
    case 'url':
      return `There’s no model list at ${provider.baseUrl}. Check the address.`;
    case 'network':
      return provider.local
        ? `Couldn’t reach ${hostOf(provider.baseUrl)}. Is ${provider.name} running?`
        : `Couldn’t reach ${hostOf(provider.baseUrl)}. Check the address and your connection.`;
    case 'sign-in':
      return `Sign in to ${provider.name} to use it.`;
    case 'other':
      return `Couldn’t list ${provider.name}’s models.`;
  }
}

/** A few words for a provider's state in its row: what is wrong, not how to fix it. */
export function problemLabel(error: string, local = false): string {
  switch (problemOf(error)) {
    case 'env':
      return `${variableIn(error)} isn’t set`;
    case 'key':
      return 'Key not accepted';
    case 'url':
      return 'No model list at its address';
    case 'network':
      return local ? 'Not running' : 'Can’t reach it';
    case 'sign-in':
      return 'Not signed in';
    case 'other':
      return 'Can’t list models';
  }
}

/** What `check_provider` answers. */
export type CheckResult =
  { models: string[]; error?: undefined } | { models?: undefined; error: string };

/**
 * Lists the models `provider`, not yet saved, offers with the key typed for
 * it (`check_provider` in crates/core/src/app.rs). A host that cannot ask
 * fails the call; the caller decides what that means.
 */
export async function checkProvider(provider: ProviderConfig): Promise<CheckResult> {
  const answer = await backend<CheckResult>('check_provider', { provider });
  if (!answer || (!Array.isArray((answer as { models?: unknown }).models) && !answer.error))
    throw new Error('The host sent no answer to check_provider');
  return answer;
}

/** "42 models", "1 model". */
export function modelCount(count: number): string {
  return count === 1 ? '1 model' : `${count} models`;
}
