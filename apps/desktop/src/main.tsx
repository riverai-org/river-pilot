import { PrepareError, bootstrap } from './bootstrap';

if (import.meta.env.VITE_DESKTOP_TEST === '1') {
  const errors: string[] = [];
  (window as unknown as { __riverPilotErrors: string[] }).__riverPilotErrors = errors;
  window.addEventListener('error', (event) =>
    errors.push(String((event.error as Error | undefined)?.stack ?? event.message)),
  );
  window.addEventListener('unhandledrejection', (event) =>
    errors.push(String((event.reason as Error | undefined)?.stack ?? event.reason)),
  );
  const { forbidClipboard } = await import('./clipboard');
  forbidClipboard();
  const { getCurrentWindow } = await import('@tauri-apps/api/window');
  performance.mark('river-pilot-startup-window', {
    detail: { visible: await getCurrentWindow().isVisible() },
  });
  await import('@wdio/tauri-plugin');
}
// Every launch, while the backend starts and before the app's modules, some
// of which read storage as they load, are imported: this machine's deletion
// of local history, if one is under way, failed or not yet cleared for, is
// followed by its record, as long as it takes.
const follow = async (holding: (on: boolean) => void) => {
  const [{ followHistory, renderOnStartup }, { invoke }] = await Promise.all([
    import('./localHistory'),
    import('@tauri-apps/api/core'),
  ]);
  try {
    return await followHistory({
      state: () => invoke('history_state'),
      ensure: () => invoke('ensure_daemon'),
      retry: () => invoke('history_retry'),
      clearCompose: () => invoke('compose_clear'),
      unseal: () => invoke('compose_unseal'),
      render: (view) => {
        const message = document.getElementById('startup-message');
        if (message) renderOnStartup(message, view);
      },
      holding,
    });
  } catch (error) {
    throw new PrepareError(
      `River Pilot could not finish clearing this window after deleting this computer’s history: ${String(error)}\nRestart River Pilot to try again.`,
    );
  }
};
void bootstrap(async () => {
  const [{ mount }, { loadCompose }] = await Promise.all([import('./mount'), import('./compose')]);
  await loadCompose();
  return mount;
}, follow);
