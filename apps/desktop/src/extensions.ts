import { registeredExtensions } from '@river-pilot-extensions';

/** One diagnostic key/value row an extension may display in Settings -> About. */
export interface ExtensionAboutRow {
  label: string;
  value: string;
}

/**
 * Frontend extension contract for pluggable downstream modules.
 *
 * Open-source River Pilot binds `@river-pilot-extensions` to `extensionsDefault.ts`
 * (an empty list). Downstream builds point `RIVER_PILOT_FRONTEND_EXTENSION` at
 * their extension entrypoint when building Vite bundles.
 */
export interface FrontendExtension {
  readonly id: string;
  readonly label: string;
  readonly badge?: string;
  readonly urlScheme?: string;
  readonly aboutRows?: () => ExtensionAboutRow[];
}

export function getFrontendExtensions(): readonly FrontendExtension[] {
  return registeredExtensions;
}

export function getExtensionBadge(): string | undefined {
  for (const ext of registeredExtensions) {
    if (ext.badge) return ext.badge;
  }
  return undefined;
}

export function getUrlScheme(): string {
  for (const ext of registeredExtensions) {
    if (ext.urlScheme) return ext.urlScheme;
  }
  return 'river-pilot';
}
