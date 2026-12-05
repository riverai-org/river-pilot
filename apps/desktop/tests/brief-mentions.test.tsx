// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { resetBriefStateForTest } from '../src/briefState';
import { composerDraft } from '../src/composerDrafts';
import { ThreadDirectory } from '../src/hooks';
import { insertInMessage } from '../src/QuoteSelection';
import { ThreadChat } from '../src/ThreadChat';
import {
  briefMentionToken,
  composerText,
  matchBriefs,
  type MentionCandidate,
} from '../src/threadMentions';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
  workflow: vi.fn(async () => ({ plans: [] })),
  isLinkError: () => false,
}));

const chief: MentionCandidate = {
  id: 'chief-thread',
  title: 'Chief of Staff',
  placement: 'active',
};

let container: HTMLDivElement;
let root: Root;

const subject: Thread = {
  id: 'active-thread',
  title: 'Active',
  cwd: '/tmp',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
};

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: false,
    addEventListener() {},
    removeEventListener() {},
  }));
  localStorage.clear();
  resetBriefStateForTest();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('formats, matches, and parses brief links without swallowing prose brackets or breaking on backslashes/newlines', () => {
  const token = briefMentionToken({ id: 'b-1', title: 'Hourly [Status]\nPath C:\\' });
  expect(token).toBe('[Hourly Status Path C:](brief:b-1)');

  const view = composerText(`Check ${token} please`);
  expect(view.shown).toBe('Check Hourly Status Path C: please');
  expect(view.mentions).toEqual([
    expect.objectContaining({
      id: 'b-1',
      brief: true,
      label: 'Hourly Status Path C:',
      shownStart: 6,
      shownEnd: 27,
    }),
  ]);

  // An unclosed `[` earlier on the line must NOT be absorbed into the brief chip.
  const withBracket = composerText('See [notes: [Daily](brief:abc-1) done');
  expect(withBracket.shown).toBe('See [notes: Daily done');
  expect(withBracket.mentions).toEqual([
    expect.objectContaining({
      id: 'abc-1',
      brief: true,
      label: 'Daily',
      shownStart: 12,
      shownEnd: 17,
    }),
  ]);

  const ranked = matchBriefs(
    [
      { id: '1', title: 'GPU Audit', summary: 'Latency breakdown', at: '2026-12-01T10:00:00Z' },
      { id: '2', title: 'Latency Report', summary: 'P99 numbers', at: '2026-12-02T10:00:00Z' },
      { id: '3', title: 'Morning Brief', summary: 'Quick sync', at: '2026-12-03T10:00:00Z' },
    ],
    'lat',
  );
  expect(ranked.map((b) => b.id)).toEqual(['2', '1']);
});

it('offers briefs in @ completions and supports undo/redo for both @ completion and Link to chat', async () => {
  vi.mocked(workflow).mockResolvedValue({
    plans: [
      {
        id: 'brief-active',
        threadId: 'chief-thread',
        kind: 'brief',
        title: 'Hourly Digest',
        summary: 'Cluster healthy',
        revision: 1,
        at: '2026-12-04T18:00:00Z',
        unread: true,
        archived: false,
      },
      {
        id: 'brief-archived',
        threadId: 'chief-thread',
        kind: 'brief',
        title: 'Archived Digest',
        summary: 'Old',
        revision: 1,
        at: '2026-12-01T18:00:00Z',
        unread: false,
        archived: true,
      },
    ],
  });

  const transcripts = createTranscriptCache(async () => ({
    threadId: subject.id,
    items: [],
    before: null,
  }));
  await act(async () =>
    root.render(
      <ThreadDirectory.Provider value={[chief]}>
        <ThreadChat
          thread={subject}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => subject)}
          fail={vi.fn()}
          config={defaultConfig}
          openPalette={vi.fn()}
        />
      </ThreadDirectory.Provider>,
    ),
  );

  const textarea = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  const valueSetter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  const typeValue = async (next: string) => {
    await act(async () => {
      textarea.focus();
      textarea.dispatchEvent(new Event('beforeinput', { bubbles: true, cancelable: true }));
      valueSetter.call(textarea, next);
      textarea.setSelectionRange(next.length, next.length);
      textarea.dispatchEvent(
        new InputEvent('input', { bubbles: true, inputType: 'insertText', data: next }),
      );
    });
  };
  const undo = async () => {
    await act(async () => {
      textarea.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'z', metaKey: true, bubbles: true, cancelable: true }),
      );
    });
  };
  const redo = async () => {
    await act(async () => {
      textarea.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'z',
          metaKey: true,
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
  };

  // Type draft text + `@dig` and pick the matching non-archived brief.
  await typeValue('Check @dig');
  await act(async () => {
    await Promise.resolve();
  });

  const options = [...container.querySelectorAll<HTMLLIElement>('[role="option"]')];
  expect(options.map((o) => o.querySelector('strong')?.textContent)).toEqual(['Hourly Digest']);
  await act(async () => {
    options[0].dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
  });

  expect(composerDraft(subject).text).toBe('Check [Hourly Digest](brief:brief-active) ');
  expect(container.querySelector('.composer-mention.composer-brief')?.textContent).toBe(
    'Hourly Digest',
  );

  // Undo reverts ONLY the @ completion back to `Check @dig`, preserving prior typing.
  await undo();
  expect(composerDraft(subject).text).toBe('Check @dig');
  await redo();
  expect(composerDraft(subject).text).toBe('Check [Hourly Digest](brief:brief-active) ');

  // Inserting a brief directly via Link to chat appends another brief chip and is also undoable.
  await act(async () => {
    insertInMessage(subject.id, briefMentionToken({ id: 'brief-2', title: 'Second Report' }));
  });
  expect(composerDraft(subject).text).toBe(
    'Check [Hourly Digest](brief:brief-active) [Second Report](brief:brief-2) ',
  );
  expect(container.querySelectorAll('.composer-mention.composer-brief')).toHaveLength(2);

  await undo();
  expect(composerDraft(subject).text).toBe('Check [Hourly Digest](brief:brief-active) ');
});
