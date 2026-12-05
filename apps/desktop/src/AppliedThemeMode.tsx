import { useEffect, useLayoutEffect, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useThemeMode } from './themeMode';

/**
 * Keeps the window in the saved mode, light or dark, following the system while none is
 * saved. It draws nothing: Settings › Appearance and the palette choose the mode.
 */
export function AppliedThemeMode({ fail }: { fail(error: unknown): void }) {
  const preference = useThemeMode();
  const [system] = useState(() => window.matchMedia('(prefers-color-scheme: dark)'));
  const [systemDark, setSystemDark] = useState(system.matches);
  const theme = preference ?? (systemDark ? 'dark' : 'light');

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
  }, [theme]);
  useEffect(() => {
    void getCurrentWindow().setTheme(preference).catch(fail);
  }, [preference, fail]);
  useEffect(() => {
    const syncSystem = () => setSystemDark(system.matches);
    system.addEventListener('change', syncSystem);
    return () => system.removeEventListener('change', syncSystem);
  }, [system]);
  return null;
}
