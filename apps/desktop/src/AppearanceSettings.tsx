import type { ReactNode } from 'react';
import { ChoiceTiles, ModeSwatch } from './ChoiceTiles';
import { ThemePicker } from './ThemePicker';
import { SettingsGroup } from './settingsSearch';
import { chooseThemeMode, useThemeMode, type ThemeMode } from './themeMode';
import { ThemeFiles } from './ThemeFiles';
import { UI_ZOOMS, setUiZoom, useUiZoom } from './uiZoom';

const MODES = ([null, 'light', 'dark'] as const).map((value) => ({
  value: value as ThemeMode,
  name: value === null ? 'Auto' : value === 'light' ? 'Light' : 'Dark',
  about: value === null ? 'Light or dark, as the system is' : `Always ${value}`,
  swatch: <ModeSwatch mode={value} />,
}));

/**
 * Settings › Appearance: the theme and its mode, your own themes, and the
 * text: the window's zoom, then `text`, the chat's own size. The theme, mode
 * and zoom are kept by this window, not in the config file, and apply as
 * they are chosen.
 */
export function AppearanceSettings({
  zoomKeys,
  layout,
  text,
}: {
  zoomKeys: { in: string; out: string };
  /** The Layout group, whose settings are in the config file. */
  layout?: ReactNode;
  /** Settings of the text kept in the config file, under the window's own. */
  text?: ReactNode;
}) {
  const mode = useThemeMode();
  const zoom = useUiZoom();
  return (
    <>
      <SettingsGroup title="Theme">
        <ThemePicker />
        <p className="muted">Pointing at a theme shows it on the whole window.</p>
      </SettingsGroup>
      <ThemeFiles />
      <SettingsGroup title="Mode">
        <ChoiceTiles
          label="Mode"
          search="river-pilot-theme light dark auto"
          value={mode}
          options={MODES}
          choose={(value) => {
            chooseThemeMode(value);
          }}
        />
        <p className="muted">Auto follows the system. Every theme has a light and a dark.</p>
      </SettingsGroup>
      {layout}
      <SettingsGroup title="Text">
        <label>
          <span>Window text size</span>
          <select
            data-search="river-pilot-ui-zoom"
            value={zoom}
            onChange={(event) => setUiZoom(Number(event.target.value))}
          >
            {UI_ZOOMS.map((percent) => (
              <option key={percent} value={percent}>
                {percent}%
              </option>
            ))}
          </select>
        </label>
        <p className="muted">
          Zooms the whole window, text and controls together.
          {zoomKeys.in && zoomKeys.out && ` ${zoomKeys.in} and ${zoomKeys.out} do the same.`}
        </p>
        {text}
      </SettingsGroup>
    </>
  );
}
