// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { loadDrafts, updateComposerDraft } from '../src/composerDrafts';
import { ThreadDirectory } from '../src/hooks';
import { ThreadChat } from '../src/ThreadChat';
import { mentionToken, type MentionCandidate } from '../src/threadMentions';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string) => (command === 'list_workspace_files' ? [] : undefined)),
}));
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
  id: 'af83e517-0737-4b48-a262-db362b274804',
  title: 'Chief of Staff',
  placement: 'active',
};
const link = mentionToken(chief);

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();

function thread(id: string, draft = ''): Thread {
  return {
    id,
    title: 'Thread',
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft,
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

async function mount(subject: Thread) {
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
          fail={fail}
          config={defaultConfig}
          openPalette={vi.fn()}
        />
      </ThreadDirectory.Provider>,
    ),
  );
  return container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
}

async function type(
  input: HTMLTextAreaElement,
  value: string,
  caret = value.length,
  selected?: [number, number],
) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    input.focus();
    if (selected) input.setSelectionRange(...selected);
    input.dispatchEvent(new Event('beforeinput', { bubbles: true, cancelable: true }));
    setter.call(input, value);
    input.setSelectionRange(caret, caret);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

function expectChip(input: HTMLTextAreaElement, shown: string) {
  expect(input.value).toBe(shown);
  expect(input.value).not.toContain('](thread:');
  const chips = [...container.querySelectorAll('.composer-mention')];
  expect(chips.map((chip) => [chip.textContent, chip.getAttribute('data-thread-id')])).toEqual([
    ['@Chief of Staff', chief.id],
  ]);
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('shows a thread picked from @ completions as a chip', async () => {
  const input = await mount(thread('autocomplete'));
  await type(input, 'Ask @chi');
  const option = container.querySelector('[aria-label="Thread completions"] li')!;
  await act(async () => {
    option.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
  });
  expectChip(input, 'Ask @Chief of Staff ');
  await type(input, 'Ask @Chief of Staff that');
  expectChip(input, 'Ask @Chief of Staff that');
  expect(fail).not.toHaveBeenCalled();
});

it('shows a pasted thread link as a chip with the caret after it', async () => {
  const input = await mount(thread('paste'));
  await type(input, 'Ask  that', 4);
  await type(input, `Ask ${link} that`, 4 + link.length);
  expectChip(input, 'Ask @Chief of Staff that');
  expect(input.selectionStart).toBe('Ask @Chief of Staff'.length);
});

it('shows a restored draft link as a chip', async () => {
  loadDrafts([{ threadId: 'restored', text: `${link} that `, attachments: [], rev: 1 }]);
  expectChip(await mount(thread('restored')), '@Chief of Staff that ');
});

it('shows a host-saved draft link as a chip', async () => {
  expectChip(await mount(thread('host-draft', `Ask ${link}`)), 'Ask @Chief of Staff');
});

it('shows a link inserted by the app as a chip', async () => {
  const input = await mount(thread('inserted'));
  await act(async () =>
    updateComposerDraft('inserted', (draft) => ({ ...draft, text: `${link} that` })),
  );
  expectChip(input, '@Chief of Staff that');
});

it('deletes the whole chip on backspace and keeps the written link otherwise', async () => {
  const input = await mount(thread('backspace', `Ask ${link} that`));
  const end = 'Ask @Chief of Staff'.length;
  await type(input, 'Ask @Chief of Staf that', end - 1);
  expect(input.value).toBe('Ask  that');
  expect(input.selectionStart).toBe(4);
  expect(container.querySelector('.composer-mention')).toBeNull();
});

it('copies and cuts the written link, so pasting it back gives the chip again', async () => {
  const input = await mount(thread('copy', `Ask ${link} that`));
  const clipboard = (kind: 'copy' | 'cut') => {
    const data = new Map<string, string>();
    const event = Object.assign(new Event(kind, { bubbles: true, cancelable: true }), {
      clipboardData: { setData: (type: string, value: string) => data.set(type, value) },
    });
    input.dispatchEvent(event);
    return { data, event };
  };
  input.setSelectionRange(0, 'Ask @Chief of Staff'.length);
  const copied = clipboard('copy');
  expect(copied.event.defaultPrevented).toBe(true);
  expect(copied.data.get('text/plain')).toBe(`Ask ${link}`);
  input.setSelectionRange(4, 'Ask @Chief of Staff'.length);
  await act(async () => {
    expect(clipboard('cut').data.get('text/plain')).toBe(link);
  });
  expect(input.value).toBe('Ask  that');
  expect(input.selectionStart).toBe(4);
});

it('refuses to drag a selection holding a chip, so moving it cannot drop its thread', async () => {
  const input = await mount(thread('drag', `Ask ${link} that`));
  const drag = () => {
    const event = new Event('dragstart', { bubbles: true, cancelable: true });
    input.dispatchEvent(event);
    return event.defaultPrevented;
  };
  input.setSelectionRange(0, 'Ask @Chief'.length);
  expect(drag()).toBe(true);
  input.setSelectionRange('Ask @Chief of Staff '.length, input.value.length);
  expect(drag()).toBe(false);
  expectChip(input, 'Ask @Chief of Staff that');
});

it('replaces a selected chip with exactly what was typed', async () => {
  const input = await mount(thread('overwrite', `Ask ${link}`));
  await type(input, 'Ask @', 5, [4, 'Ask @Chief of Staff'.length]);
  expect(input.value).toBe('Ask @');
  expect(container.querySelector('.composer-mention')).toBeNull();
});

it('undoes and redoes a chip deletion with its thread intact', async () => {
  const input = await mount(thread('undo', `Ask ${link} that`));
  const key = async (init: KeyboardEventInit) => {
    await act(async () => {
      input.dispatchEvent(
        new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'z', ...init }),
      );
    });
  };
  await type(input, 'Ask @Chief of Staf that', 'Ask @Chief of Staf'.length);
  expect(input.value).toBe('Ask  that');
  await key({ metaKey: true });
  expectChip(input, 'Ask @Chief of Staff that');
  expect(input.selectionStart).toBe('Ask @Chief of Staff'.length);
  await key({ metaKey: true, shiftKey: true });
  expect(input.value).toBe('Ask  that');
  await key({ ctrlKey: true });
  expectChip(input, 'Ask @Chief of Staff that');
});
