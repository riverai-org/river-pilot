import { useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { report } from './report';
import { SettingsGroup } from './settingsSearch';
import type { FaintPair } from './themeContrast';
import { faintPairs, type UnreadableTheme } from './userTheme';
import { refreshUserThemes, useUserThemes } from './userThemes';

const PROBLEMS: Record<UnreadableTheme['problem'], string> = {
  too_large: 'Larger than 64 KB.',
  unreadable: 'Could not be read.',
  not_json: 'Not JSON.',
  shape: 'Needs a name, and a light or a dark set of colours.',
  unknown_key: 'Sets something a theme cannot.',
  color: 'One colour is not a hex, rgb(), hsl() or oklch() colour.',
  empty: 'Sets no colours.',
};

/** How many faint pairs a line names before it counts the rest. */
const NAMED = 3;

const pair = ({ ink, ground, ratio, needs }: FaintPair) =>
  `${ink} on ${ground} is ${ratio}:1 and needs ${needs}:1`;

function Faint({ name, modes }: { name: string; modes: ReturnType<typeof faintPairs> }) {
  return (
    <li>
      <strong>{name}</strong> is hard to read in places.{' '}
      {modes.map(({ mode, pairs }) => {
        const more = pairs.length - NAMED;
        return (
          <span key={mode}>
            In {mode}: {pairs.slice(0, NAMED).map(pair).join(', ')}
            {more > 0 && `, and ${more} more`}.{' '}
          </span>
        );
      })}
    </li>
  );
}

/**
 * Settings › Appearance › Your own: where theme files go, which of them are
 * not themes and why, and which are below the contrast bar. A faint theme
 * still loads; this only says so.
 */
export function ThemeFiles() {
  const { folder, themes, unreadable } = useUserThemes();
  useEffect(() => {
    // The folder is read when this page opens, and when the window comes back from an editor.
    const refresh = () => void refreshUserThemes();
    refresh();
    window.addEventListener('focus', refresh);
    return () => window.removeEventListener('focus', refresh);
  }, []);
  const faint = themes
    .map((theme) => ({ file: theme.file, name: theme.name, modes: faintPairs(theme) }))
    .filter(({ modes }) => modes.length > 0);
  return (
    <SettingsGroup title="Your own themes" className="user-themes">
      <div className="settings-row">
        <span>
          A theme is one JSON file{folder && ' in '}
          {folder && <code>{folder}</code>}
        </span>
        <button
          type="button"
          onClick={() => {
            void invoke('open_themes_folder').catch(report);
          }}
        >
          Open themes folder
        </button>
      </div>
      {faint.length + unreadable.length > 0 && (
        <ul className="muted">
          {faint.map(({ file, name, modes }) => (
            <Faint key={file} name={name} modes={modes} />
          ))}
          {unreadable.map(({ file, problem, where }) => (
            <li key={file}>
              <code>{file}</code> is not a theme. {PROBLEMS[problem]}
              {where && ` It is ${where}.`}
            </li>
          ))}
        </ul>
      )}
    </SettingsGroup>
  );
}
