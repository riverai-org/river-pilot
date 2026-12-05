import type { ProviderConfig, ProviderPreset } from './types';

/**
 * A provider's logo in a rounded tile: its preset's mark (`icon`, one SVG
 * path on a 24×24 grid, in the text's color), a server for a custom one, else
 * the first letter of its name, which only a provider no preset made shows.
 */
export function ProviderIcon({
  preset,
  name,
}: {
  preset: Pick<ProviderPreset, 'icon' | 'connect'> | undefined;
  name: string;
}) {
  return (
    <span className="provider-icon" aria-hidden="true">
      {preset?.icon ? (
        <svg viewBox="0 0 24 24">
          <path d={preset.icon} />
        </svg>
      ) : preset?.connect === 'custom' ? (
        <svg viewBox="0 0 24 24" className="provider-icon-outline">
          <rect x="4" y="4.5" width="16" height="6" rx="1.5" />
          <rect x="4" y="13.5" width="16" height="6" rx="1.5" />
          <path d="M7.5 7.5h.01M7.5 16.5h.01" />
        </svg>
      ) : (
        <span>{(name.trim()[0] ?? '?').toUpperCase()}</span>
      )}
    </span>
  );
}

/** A base URL as written, compared without its case or a trailing slash. */
const sameUrl = (a: string, b: string) =>
  a.trim().replace(/\/+$/, '').toLowerCase() === b.trim().replace(/\/+$/, '').toLowerCase();

/**
 * The preset whose mark a provider shows: the one that made it, else one
 * whose providers it points at, as a provider written by hand or made by a
 * preset this host lacks does (OpenAI's base URL shows OpenAI's mark). Only
 * its mark: such a provider is still no preset's.
 */
export function markPreset(
  provider: Pick<ProviderConfig, 'preset' | 'baseUrl'>,
  presets: ProviderPreset[] | undefined,
): ProviderPreset | undefined {
  const made = presets?.find((preset) => preset.id === provider.preset);
  return (
    made ??
    presets?.find(
      (preset) =>
        preset.connect !== 'custom' &&
        preset.providers.some((template) => sameUrl(template.baseUrl, provider.baseUrl)),
    )
  );
}
