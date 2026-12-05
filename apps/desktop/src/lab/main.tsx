import { emit } from '@tauri-apps/api/event';
import { applyPalette, currentPalette } from '../colorTheme';
import { NAVIGATION_KEY, type NavigationState } from '../navigation';
import { runAction } from '../keys';
import { startFlight } from './flightSim';
import { installHost } from './host';
import { scenes, type Scene, type SceneName } from './scenes';

/**
 * The UI lab: the real window on a fake host, with no daemon and no model.
 * `lab.html` lists the scenes; `lab.html?scene=threads&theme=light&palette=mac`
 * opens one in a mode and a theme. `&width=900` lays it out as a window that
 * wide would, whatever the browser's width: 900 has the workspace pane as a
 * sheet, 480 the thread list too.
 */
const params = new URLSearchParams(location.search);
const name = params.get('scene');

function index(root: HTMLElement) {
  document.title = 'River Pilot UI lab';
  const list = document.createElement('ul');
  for (const [key, value] of Object.entries(scenes)) {
    const item = document.createElement('li');
    for (const theme of ['dark', 'light']) {
      const link = document.createElement('a');
      link.href = `?scene=${key}&theme=${theme}`;
      link.textContent = theme === 'dark' ? key : 'light';
      item.append(link, ' ');
    }
    for (const width of [900, 480]) {
      const link = document.createElement('a');
      link.href = `?scene=${key}&theme=dark&width=${width}`;
      link.textContent = `${width} px`;
      item.append(link, ' ');
    }
    item.append(value.about);
    list.append(item);
  }
  const heading = document.createElement('h1');
  heading.textContent = 'River Pilot UI lab';
  const note = document.createElement('p');
  note.textContent =
    'Each scene is the real window on a fake host. Nothing here reaches a daemon or a model.';
  root.replaceChildren(heading, note, list);
  root.style.cssText =
    'font: 14px/1.6 system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", "Ubuntu Sans", Ubuntu, Cantarell, "Noto Sans", "Liberation Sans", sans-serif; padding: 32px; max-width: 720px';
}

async function open(scene: SceneName) {
  document.title = `River Pilot UI lab: ${scene}`;
  const theme = params.get('theme') === 'light' ? 'light' : 'dark';
  const { selected, opens, runs, destination, simulates }: Scene = scenes[scene];
  // A scene starts from nothing the last one left behind, then from the two
  // things the window reads before its first render: theme and open thread.
  localStorage.clear();
  sessionStorage.clear();
  localStorage.setItem('river-pilot-theme', theme);
  const palette = params.get('palette');
  if (palette) localStorage.setItem('river-pilot-palette', palette);
  // `&version=calm` opens a version of the Sortie theme, and the address follows the version
  // chosen from then on, so a reload keeps it.
  const version = params.get('version');
  if (version) localStorage.setItem('river-pilot-sortie-version', version);
  new MutationObserver(() => {
    const worn = document.documentElement.dataset.sortieVersion;
    if (!worn || worn === params.get('version')) return;
    params.set('version', worn);
    history.replaceState(null, '', `?${params}`);
  }).observe(document.documentElement, { attributeFilter: ['data-sortie-version'] });
  if (selected) localStorage.setItem('river-pilot-selected', selected);
  if (destination)
    sessionStorage.setItem(
      NAVIGATION_KEY,
      JSON.stringify({
        back: [],
        current: { location: { thread: selected ?? undefined, destination } },
        forward: [],
      } satisfies NavigationState),
    );
  const width = Number(params.get('width'));
  if (width > 0) {
    // The window reads its layout from its own width, so the lab answers for it.
    Object.defineProperty(window, 'innerWidth', { configurable: true, get: () => width });
    root.style.cssText = `width: ${width}px; margin: 0 auto`;
  }
  document.documentElement.dataset.theme = theme;
  applyPalette(currentPalette());
  const report = installHost(scenes[scene]);
  // For the console and for scripts: what went unanswered, and a way to send
  // the window an event a host or the menu bar would (`river-pilot-open-settings`).
  const lab = { ...report, emit };
  Object.assign(window, { __riverPilotLab: lab });
  const [{ mount }, { loadCompose }] = await Promise.all([
    import('../mount'),
    import('../compose'),
  ]);
  await loadCompose();
  mount();
  // A scene that simulates changes by itself from here on; `__riverPilotLab.flight`
  // stops it, starts it again, and makes several things happen at once.
  if (simulates) startFlight(scenes[scene], lab);
  if (opens) {
    // The window starts listening some frames after it mounts, and an event
    // sent before then is lost: send it until a dialog shows.
    const send = () => {
      if (document.querySelector('.modal')) return;
      void emit(opens);
      requestAnimationFrame(send);
    };
    send();
  }
  // The window takes the action once its shortcut listener is up.
  const press = (action: NonNullable<Scene['runs']>) => {
    if (!runAction(action)) requestAnimationFrame(() => press(action));
  };
  if (runs) press(runs);
}

const root = document.getElementById('root')!;
// A scene clears this origin's storage, which inside the River Pilot window is the
// app's own: its panes, drafts and theme. The lab is for a browser.
if ('__TAURI_INTERNALS__' in window)
  root.textContent =
    'The UI lab runs in a browser, not in the River Pilot window. Open this address in one.';
// `lab.html?sounds=1` is not a scene: a board to hear each of Sortie's sounds by itself.
else if (params.has('sounds'))
  void import('./soundBoard').then(({ mountSoundBoard }) => mountSoundBoard(root));
else if (name && name in scenes) void open(name as SceneName);
else index(root);
