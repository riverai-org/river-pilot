import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { UpdateDialog, type Updates } from '../src/UpdateControls';
import type { UpdatePhase } from '../src/updateInstall';

function render(phase: UpdatePhase) {
  const updates: Updates = {
    status: {
      currentBuildId: '260929-deadbeef',
      development: false,
      available: { buildId: '260929-abcdef01', notes: null },
      phase,
      received: 50,
      total: 100,
      error: null,
    },
    phase,
    progress: 50,
    busy: phase !== 'idle' && phase !== 'ready',
    changingChannel: false,
    checking: phase === 'checking',
    checked: false,
    setChannel: vi.fn(),
    error: '',
    open: true,
    setOpen: vi.fn(),
    dismiss: vi.fn(),
    saving: false,
    check: vi.fn(),
    install: vi.fn(),
    checksEnded: 0,
    failure: { shown: null, dismiss: vi.fn() },
    goingBack: null,
    goBack: vi.fn(),
    cancelGoBack: vi.fn(),
    restart: {
      sequence: null,
      failure: null,
      start: vi.fn(),
      cancel: vi.fn(),
      clearFailure: vi.fn(),
    },
  };
  return renderToStaticMarkup(<UpdateDialog updates={updates} />);
}

describe('background update dialog', () => {
  it.each(['checking', 'downloading', 'staging'] as const)(
    'can be closed while %s and cannot restart early',
    (phase) => {
      const html = render(phase);
      expect(html).toMatch(/<button>Later<\/button>/);
      expect(html).toMatch(/<button class="primary" disabled="">Restart<\/button>/);
      expect(html).toContain('aria-busy="false"');
    },
  );
  it('offers Restart only after staging completes', () => {
    expect(render('ready')).toMatch(/<button class="primary">Restart<\/button>/);
  });
  it('cannot be closed while the restart is handed over', () => {
    expect(render('installing')).toMatch(/<button disabled="">Close<\/button>/);
    expect(render('installing')).toContain('Restarting…');
  });
});
