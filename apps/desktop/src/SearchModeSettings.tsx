import type { ReactNode } from 'react';
import { SettingsGroup } from './settingsSearch';
import type { SearchMode, WebSearchModeConfig } from './types';

const MODES: { value: SearchMode; label: string; detail: string }[] = [
  {
    value: 'hosted',
    label: 'Provider-hosted',
    detail: 'OpenAI and Claude models use their provider’s own web search, where they can.',
  },
  {
    value: 'serper',
    label: 'Serper',
    detail:
      'Models search through Serper with the API key below. Without a key, only models on an account that offers search can.',
  },
  {
    value: 'none',
    label: 'None',
    detail: 'No search tool. Agents can still fetch web pages with curl.',
  },
];

/** The mode in effect, with an unsaved choice: provider-hosted by default. */
export function searchMode(
  setting: WebSearchModeConfig | undefined,
  edited: (path: string) => unknown,
): SearchMode {
  return (edited('webSearchMode.mode') as SearchMode | undefined) ?? setting?.mode ?? 'hosted';
}

/**
 * Which web search agents get: provider-hosted, Serper, or none. Saved to
 * `web-search-mode.toml`; the hosted search's options keep their defaults
 * unless that file sets them. Applies at each thread's next turn.
 */
export function SearchModeSettings({
  setting,
  edited,
  set,
  check,
}: {
  setting: WebSearchModeConfig;
  edited: (path: string) => unknown;
  set: (path: string[], value: unknown) => void;
  check: (path: string[], current: boolean, label: string) => ReactNode;
}) {
  const mode = searchMode(setting, edited);
  return (
    <SettingsGroup title="Web search" aria-label="Search mode" className="search-mode">
      <div
        role="radiogroup"
        aria-label="Search mode"
        className="search-mode-options"
        data-search="webSearchMode.mode"
      >
        {MODES.map((option) => (
          <label
            key={option.value}
            className="search-mode-option"
            aria-checked={mode === option.value}
          >
            <input
              type="radio"
              name="search-mode"
              value={option.value}
              checked={mode === option.value}
              onChange={() => set(['webSearchMode', 'mode'], option.value)}
            />
            <span>
              <strong>{option.label}</strong>
              <span className="muted">{option.detail}</span>
            </span>
          </label>
        ))}
      </div>
      {mode === 'hosted' &&
        check(
          ['webSearchMode', 'serperFallback'],
          setting.serperFallback,
          'Other models use Serper when an API key is saved',
        )}
      <p className="muted">Changes apply to each thread’s next turn.</p>
    </SettingsGroup>
  );
}
