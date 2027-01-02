import { useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { applyPalette, palettes } from '../colorTheme';
import { scenes, type SceneName } from './scenes';
import { examples } from './Examples';
import '../style.css';
import '../turn.css';
import '../states.css';
import '../settings.css';
import '../answer.css';
import '../themes.css';
import '../sortie.css';
import './catalog.css';

export const groups: Record<string, SceneName[]> = {
  'Threads & warps': [
    'threads',
    'new-thread',
    'empty',
    'states',
    'thread-menu',
    'populated',
    'crowded',
    'move-under',
    'mirrored',
    'flight',
  ],
  Conversation: [
    'composer',
    'find-in-chat',
    'turn',
    'live-run',
    'exit',
    'task-list',
    'images',
    'notices',
    'reminder',
    'reminders',
    'question',
    'approval',
    'approval-thread',
  ],
  Workspace: ['plan', 'brief', 'share', 'document-reader', 'changes', 'quick-open', 'palette'],
  Activity: [
    'history',
    'empty-history',
    'inbox',
    'empty-inbox',
    'pull-requests',
    'empty-prs',
    'destinations',
  ],
  Delegation: [
    'chief-hint',
    'chief',
    'chief-warp',
    'chief-decisions',
    'thread-decisions',
    'thread-decision',
    'thread-decision-long',
  ],
  'Settings & models': [
    'settings',
    'themes',
    'settings-agent',
    'settings-sharing',
    'settings-privacy',
    'settings-privacy-no-sharing',
    'settings-privacy-sharing-stopped',
    'settings-privacy-sharing-on-notice',
    'settings-keys',
    'settings-about',
    'model-menu',
    'model-menu-empty',
    'model-sharing',
    'usage-limits',
    'referral',
    'referral-paid',
    'referral-limit',
    'referral-settings',
    'providers',
    'providers-attention',
    'providers-empty',
    'add-provider',
    'billing',
    'billing-new',
    'billing-limit',
    'billing-reload',
    'billing-sold',
    'billing-not-sold',
    'billing-plans',
    'billing-paid',
    'billing-paid-sharing',
    'linked-hosts',
    'signed-in-by-host',
    'account-blocked',
  ],
  Phones: [
    'phones',
    'phones-hosted',
    'phones-hosted-down',
    'phones-new-code',
    'phones-button',
    'phones-button-off',
    'phones-allow',
    'phones-moving',
    'phones-move-now',
    'phones-leaked',
  ],
  'Setup & updates': [
    'first-run',
    'connect',
    'connect-choice',
    'connect-offer',
    'connect-added',
    'setup-warp',
    'setup-history',
    'setup-inbox',
    'setup-prs',
    'update',
    'update-behind',
    'update-restart-failed',
    'update-check-failed',
    'update-failed',
  ],
};

export function Catalog() {
  const [params, setParams] = useState(() => new URLSearchParams(location.search));
  const [revision, reset] = useState(0);
  const board = params.has('components');
  const query = params.get('q') ?? '';
  const theme = params.get('theme') === 'light' ? 'light' : 'dark';
  const palette = palettes.find((p) => p.id === params.get('palette')) ?? palettes[0];
  const width = params.get('width') ?? '';
  const section = params.get('group') ?? '';
  const display = new URLSearchParams({ theme, palette: palette.id });
  if (width) display.set('width', width);
  const link = (scene: SceneName) => `?scene=${scene}&${display}`;
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    applyPalette(palette.id);
  }, [theme, palette]);
  function change(changes: Record<string, string>) {
    const next = new URLSearchParams(params);
    for (const [key, value] of Object.entries(changes)) {
      if (value) next.set(key, value);
      else next.delete(key);
    }
    history.replaceState(null, '', next.size ? `?${next}` : location.pathname);
    setParams(next);
  }
  const words = query.toLowerCase().trim().split(/\s+/);
  const matches = (text: string) => {
    const haystack = text.toLowerCase();
    return words.every((word) => haystack.includes(word));
  };
  const cards = examples.filter((e) => matches(`${e.name} ${e.about}`));
  const sections = Object.entries(groups)
    .filter(([group]) => !section || section === group)
    .map(([group, names]) => ({
      group,
      names: names.filter((name) => matches(`${group} ${name} ${scenes[name].about}`)),
    }));
  const count = board ? cards.length : sections.reduce((sum, s) => sum + s.names.length, 0);
  return (
    <main className="lab-catalog">
      <div className="lab-inner" style={{ maxWidth: width ? `${Number(width)}px` : undefined }}>
        <header>
          <h1>River Pilot UI lab</h1>
          <p>Sample data only. No daemon, model or personal threads.</p>
        </header>
        <nav aria-label="Preview type">
          <a aria-current={!board ? 'page' : undefined} href={`?${display}`}>
            Scenes · {Object.keys(scenes).length}
          </a>
          <a aria-current={board ? 'page' : undefined} href={`?components=1&${display}`}>
            Components · {examples.length}
          </a>
          <a href="?sounds=1">Genesis sounds ↗</a>
        </nav>
        <div className="lab-controls">
          <input
            type="search"
            aria-label="Filter previews"
            placeholder={board ? 'Find a component…' : 'Find a scene or state…'}
            value={query}
            onChange={(e) => change({ q: e.target.value })}
          />
          {!board && (
            <select
              aria-label="Group"
              value={section}
              onChange={(e) => change({ group: e.target.value })}
            >
              <option value="">All groups</option>
              {Object.keys(groups).map((g) => (
                <option key={g}>{g}</option>
              ))}
            </select>
          )}
          <select
            aria-label="Theme"
            value={palette.id}
            onChange={(e) => change({ palette: e.target.value })}
          >
            {palettes.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
          <select
            aria-label="Mode"
            value={theme}
            onChange={(e) => change({ theme: e.target.value })}
          >
            <option value="dark">Dark</option>
            <option value="light">Light</option>
          </select>
          <select
            aria-label="Preview width"
            value={width}
            onChange={(e) => change({ width: e.target.value })}
          >
            <option value="">Window</option>
            {[1440, 900, 480].map((n) => (
              <option key={n} value={n}>
                {n} px
              </option>
            ))}
          </select>
          {board && <button onClick={() => reset(revision + 1)}>Reset examples</button>}
        </div>
        <p role="status">
          {count ? (
            `${count} ${board ? 'component' : 'scene'}${count === 1 ? '' : 's'}`
          ) : (
            <>
              No matching previews.{' '}
              <button onClick={() => change({ q: '', group: '' })}>Clear filters</button>
            </>
          )}
        </p>
        {board ? (
          <div className="lab-grid lab-board" key={revision}>
            {cards.map(({ name, about, Preview, scene }) => (
              <section className="lab-card" key={name}>
                <h2>{name}</h2>
                <p>{about}</p>
                <div className="lab-example">
                  <Preview />
                </div>
                <a href={link(scene)}>Open {scene} ↗</a>
              </section>
            ))}
          </div>
        ) : (
          sections.map(
            ({ group, names }) =>
              names.length > 0 && (
                <section key={group}>
                  <h2>{group}</h2>
                  <div className="lab-grid">
                    {names.map((name) => (
                      <a className="lab-card" key={name} href={link(name)}>
                        <strong>{name}</strong>
                        <span>{scenes[name].about}</span>
                      </a>
                    ))}
                  </div>
                </section>
              ),
          )
        )}
      </div>
    </main>
  );
}

export function mountCatalog(root: HTMLElement) {
  createRoot(root).render(<Catalog />);
}
