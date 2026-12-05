import type { ProviderConfig } from './types';

/**
 * The providers that show as one, each group led by its first: the
 * providers a sign-in preset adds on one account (one per wire API), as the
 * model list groups them (`group_leads` in crates/core/src/provider.rs), and
 * every other provider on its own. In the order of their leads.
 */
export function providerGroups(providers: readonly ProviderConfig[]): ProviderConfig[][] {
  const groups = new Map<string, ProviderConfig[]>();
  for (const provider of providers) {
    const key =
      provider.preset && /^session:./.test(provider.credential)
        ? JSON.stringify([provider.preset, provider.credential])
        : JSON.stringify([provider.id]);
    const group = groups.get(key);
    if (group) group.push(provider);
    else groups.set(key, [provider]);
  }
  return [...groups.values()];
}

/** The provider that leads the group of the provider `id` names, if one is configured. */
export function groupLead(
  providers: readonly ProviderConfig[],
  id: string,
): ProviderConfig | undefined {
  return providerGroups(providers).find((group) =>
    group.some((provider) => provider.id === id),
  )?.[0];
}
