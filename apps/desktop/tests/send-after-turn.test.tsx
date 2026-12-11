// @vitest-environment jsdom
import { chipText } from '../src/threadMentions';
import { act, useState, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { ThreadChat } from '../src/ThreadChat';
import { act as appAction } from '../src/api';
import { useEscape } from '../src/hooks';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Config, type QueuedMessage, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({
    docs: [],
    skills: [{ name: 'review', path: '/skills/review', description: 'Review changes' }],
    invalidSkills: [],
  })),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();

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

function busyThread(): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'Busy',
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
    status: 'running',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

async function mount(enabled: boolean, queued: QueuedMessage[] = [], config: Partial<Config> = {}) {
  const thread = busyThread();
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const render = (messages: QueuedMessage[]) =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={messages.map((message) => ({ ...message, threadId: thread.id }))}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          config={{ ...defaultConfig, ...config, sendAfterTurn: { enabled } }}
          openPalette={vi.fn()}
        />,
      ),
    );
  await render(queued);
  return { thread, render };
}

const input = () => container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;

async function type(value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input(),
      value,
    );
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function press(key: string, init: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  await act(async () => {
    input().dispatchEvent(event);
  });
  return event.defaultPrevented;
}

const sends = () =>
  vi
    .mocked(invoke)
    .mock.calls.filter(([command]) => command === 'compose_send')
    .map(([, args]) => (args as { message: { prompt: string; delivery: string } }).message);

const held = (prompt: string): QueuedMessage => ({
  id: crypto.randomUUID(),
  threadId: '',
  prompt,
  skills: [],
  attachments: [],
  state: 'queued',
});

it('leaves Tab ordinary while the setting is off but still shows a waiting message', async () => {
  await mount(false, [held('queued by a released client')]);
  expect(container.querySelector('[aria-label="Sent after this turn"] li')?.textContent).toContain(
    'queued by a released client',
  );
  expect(container.querySelector('.pending-submission')).toBeNull();
  await type('look at the tests first');
  expect(await press('Tab')).toBe(false);
  expect(sends()).toEqual([]);
  expect(container.querySelector('button.send')?.getAttribute('title')).toBe('Send');
  expect(await press('Enter')).toBe(true);
  expect(sends()).toMatchObject([{ prompt: 'look at the tests first', delivery: 'steer' }]);
});

it('sends after the turn with Tab when the setting is on, and lets completion keep Tab', async () => {
  await mount(true);
  await type('/rev');
  expect(container.querySelector('.slash-completer')).not.toBeNull();
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe('/review ');
  expect(sends()).toEqual([]);

  await type('once you are done, run the benchmarks');
  expect(await press('Tab')).toBe(true);
  expect(sends()).toMatchObject([
    { prompt: 'once you are done, run the benchmarks', delivery: 'queue' },
  ]);
  expect(input().value).toBe('');
  const row = container.querySelector('[aria-label="Sent after this turn"] li');
  expect(row?.textContent).toContain('once you are done, run the benchmarks');
  expect(container.querySelector('.pending-submission')).toBeNull();
});

const editButton = () =>
  container.querySelector<HTMLButtonElement>('[aria-label="Edit message sent after this turn"]');
const editor = () =>
  container.querySelector<HTMLTextAreaElement>(
    'textarea[aria-label="Message sent after this turn"]',
  );

async function typeInto(element: HTMLTextAreaElement, value: string, caret = value.length) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      element,
      value,
    );
    element.setSelectionRange(caret, caret);
    element.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function key(element: HTMLElement, name: string) {
  await act(async () => {
    element.dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true }));
  });
}

it('edits a message sent after the turn in place on the host, before the host replies', async () => {
  const message = held('run the benchmarks');
  let opened!: () => void;
  vi.mocked(appAction)
    .mockImplementationOnce(() => new Promise((resolve) => (opened = () => resolve({}))))
    .mockImplementationOnce(() => new Promise(() => {}));
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  expect(editor()?.value).toBe('run the benchmarks');
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'edit_queued',
    id: thread.id,
    request: message.id,
    editing: true,
  });
  await typeInto(editor()!, 'run the benchmarks twice');
  await key(editor()!, 'Enter');
  expect(editor()).toBeNull();
  expect(container.querySelector('.after-turn-text')?.textContent).toBe('run the benchmarks twice');
  expect(appAction).toHaveBeenCalledTimes(1);
  await act(async () => opened());
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'edit_queued',
    id: thread.id,
    request: message.id,
    prompt: 'run the benchmarks twice',
    attachments: [],
    editing: false,
  });
  expect(sends()).toEqual([]);
  expect(input().value).toBe('');
});

it('shows a waiting message’s file links by name, and edits them as chips', async () => {
  const path = `/home/u/.local/share/river-pilot/attachments/${'a'.repeat(64)}.png`;
  const message = held(`Look at [image.png](<${path}>)`);
  message.attachments = [{ path, name: 'image.png', mediaType: 'image/png' }];
  const { thread } = await mount(true, [message]);
  expect(container.querySelector('.after-turn-text')?.textContent).toBe('Look at image.png');
  await act(async () => editButton()!.click());
  expect(editor()?.value).toBe(`Look at ${chipText('image.png', true)}`);
  expect(container.querySelector('.after-turn .composer-attachment')?.textContent?.trim()).toBe(
    'image.png',
  );
  // An edit around the chip keeps the path it links.
  await typeInto(editor()!, `Look at ${chipText('image.png', true)} again`);
  await key(editor()!, 'Enter');
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'edit_queued',
    id: thread.id,
    request: message.id,
    prompt: `Look at [image.png](<${path}>) again`,
    attachments: message.attachments,
    editing: false,
  });
});

it('takes a file out of a waiting message when an edit removes its last link', async () => {
  const path = `/home/u/.local/share/river-pilot/attachments/${'b'.repeat(64)}.png`;
  const image = { path, name: 'image.png', mediaType: 'image/png' };
  const notes = { path: '/attachments/notes.txt', name: 'notes.txt', mediaType: 'text/plain' };
  const message = held(`Look at [image.png](<${path}>)`);
  message.attachments = [image, notes];
  const { thread } = await mount(true, [message]);
  // An edit that leaves the link keeps every file.
  await act(async () => editButton()!.click());
  await typeInto(editor()!, `Look at ${chipText('image.png', true)} now`);
  await key(editor()!, 'Enter');
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'edit_queued',
    id: thread.id,
    request: message.id,
    prompt: `Look at [image.png](<${path}>) now`,
    attachments: [image, notes],
    editing: false,
  });
  // One that deletes it takes that file out and keeps the unlinked one.
  await act(async () => editButton()!.click());
  await typeInto(editor()!, 'Look at  now');
  await key(editor()!, 'Enter');
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'edit_queued',
    id: thread.id,
    request: message.id,
    prompt: 'Look at  now',
    attachments: [notes],
    editing: false,
  });
});

it('takes a pasted picture out of a waiting message when an edit removes its chip', async () => {
  // In the message box a picture named Image N outlives its chip; here no tile is left to take
  // it out, so its link is all there is, on Save and on Send now alike.
  const path = `/home/u/.local/share/river-pilot/attachments/${'9'.repeat(64)}.png`;
  const picture = { path, name: 'Image 1', mediaType: 'image/png' };
  const message = held(`Look at [Image 1](<${path}>)`);
  message.attachments = [picture];
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  expect(editor()?.value).toBe(`Look at ${chipText('Image 1', true)}`);
  await typeInto(editor()!, 'Look at ');
  await key(editor()!, 'Enter');
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'edit_queued',
    id: thread.id,
    request: message.id,
    prompt: 'Look at ',
    attachments: [],
    editing: false,
  });
  await act(async () => editButton()!.click());
  await typeInto(editor()!, 'Look again');
  await act(async () => button('Send message now')!.click());
  await vi.waitFor(() =>
    expect(appAction).toHaveBeenLastCalledWith(
      expect.objectContaining({ action: 'send_queued', prompt: 'Look again', attachments: [] }),
    ),
  );
});

it("reads a chip's picture once, however much is typed ahead of it", async () => {
  const path = `/home/u/.local/share/river-pilot/attachments/${'8'.repeat(64)}.png`;
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'read_image' ? { url: 'data:image/png;base64,AQID' } : null,
  );
  const reads = () =>
    vi
      .mocked(invoke)
      .mock.calls.filter(
        ([command, args]) => command === 'read_image' && (args as { path: string }).path === path,
      ).length;
  const message = held(`Look at [image.png](<${path}>)`);
  message.attachments = [{ path, name: 'image.png', mediaType: 'image/png' }];
  await mount(true, [message]);
  await act(async () => editButton()!.click());
  await vi.waitFor(() =>
    expect(container.querySelector('.after-turn img.composer-chip-thumbnail')).not.toBeNull(),
  );
  expect(reads()).toBe(1);
  const chip = chipText('image.png', true);
  for (const typed of ['N', 'No', 'Now l']) await typeInto(editor()!, `${typed}Look at ${chip}`, 1);
  expect(container.querySelector('.after-turn img.composer-chip-thumbnail')).not.toBeNull();
  expect(reads()).toBe(1);
});

it('sends the files a pending save left, even when the host refuses that save', async () => {
  const path = `/home/u/.local/share/river-pilot/attachments/${'c'.repeat(64)}.png`;
  const message = held(`Look at [image.png](<${path}>)`);
  message.attachments = [{ path, name: 'image.png', mediaType: 'image/png' }];
  let refuseSave!: () => void;
  vi.mocked(appAction)
    .mockImplementationOnce(async () => ({}))
    .mockImplementationOnce(
      () => new Promise((_, reject) => (refuseSave = () => reject(new Error('reconnecting')))),
    )
    .mockImplementationOnce(() => new Promise(() => {}));
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, 'Look at ');
  await key(editor()!, 'Enter');
  await act(async () => button('Send message now')!.click());
  await act(async () => refuseSave());
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'send_queued',
    id: thread.id,
    request: message.id,
    delivery: 'steer',
    prompt: 'Look at ',
    attachments: [],
  });
});

it("takes the files a link pasted into the edit names, from the thread's host", async () => {
  const path = `/home/u/.local/share/river-pilot/attachments/${'f'.repeat(64)}.png`;
  vi.mocked(invoke).mockImplementation(async (command, args) =>
    command === 'read_image' && (args as { path: string }).path === path
      ? { url: 'data:image/png;base64,AQID' }
      : null,
  );
  const message = held('run the benchmarks');
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, `run the benchmarks like [shot.png](<${path}>)`);
  await key(editor()!, 'Enter');
  await vi.waitFor(() =>
    expect(appAction).toHaveBeenLastCalledWith({
      action: 'edit_queued',
      id: thread.id,
      request: message.id,
      prompt: `run the benchmarks like [shot.png](<${path}>)`,
      attachments: [{ path, name: 'shot.png', mediaType: 'image/png' }],
      editing: false,
    }),
  );
});

it('sends now the files a link pasted into the open editor names', async () => {
  const path = `/home/u/.local/share/river-pilot/attachments/${'9'.repeat(64)}.txt`;
  vi.mocked(invoke).mockImplementation(async (command, args) =>
    command === 'classify_path' ? { path: (args as { path: string }).path, kind: 'file' } : null,
  );
  const message = held('summarize');
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, `summarize [notes.txt](<${path}>)`);
  await act(async () => button('Send message now')!.click());
  await vi.waitFor(() =>
    expect(appAction).toHaveBeenLastCalledWith({
      action: 'send_queued',
      id: thread.id,
      request: message.id,
      delivery: 'steer',
      prompt: `summarize [notes.txt](<${path}>)`,
      attachments: [{ path, name: 'notes.txt', mediaType: 'text/plain' }],
    }),
  );
});

it('keeps the files an earlier save is still finding when a later save adds more', async () => {
  const pathA = `/home/u/.local/share/river-pilot/attachments/${'7'.repeat(64)}.png`;
  const pathB = `/home/u/.local/share/river-pilot/attachments/${'8'.repeat(64)}.png`;
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command !== 'read_image') return null;
    if ((args as { path: string }).path === pathA) await gate;
    return { url: 'data:image/png;base64,AQID' };
  });
  const message = held('go');
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, `go [a.png](<${pathA}>)`);
  await key(editor()!, 'Enter');
  await act(async () => editButton()!.click());
  await typeInto(editor()!, `go [a.png](<${pathA}>) [b.png](<${pathB}>)`);
  await key(editor()!, 'Enter');
  await act(async () => release());
  await vi.waitFor(() =>
    expect(appAction).toHaveBeenLastCalledWith({
      action: 'edit_queued',
      id: thread.id,
      request: message.id,
      prompt: `go [a.png](<${pathA}>) [b.png](<${pathB}>)`,
      attachments: [
        { path: pathA, name: 'a.png', mediaType: 'image/png' },
        { path: pathB, name: 'b.png', mediaType: 'image/png' },
      ],
      editing: false,
    }),
  );
});

it('sends a link to a file the message holds pointing at its copy, with no lookup', async () => {
  const here = `/home/u/.local/share/river-pilot/attachments/${'6'.repeat(64)}.png`;
  const there = `/Users/v/Library/Application Support/river-pilot/attachments/${'6'.repeat(64)}.png`;
  const message = held(`look [a.png](<${here}>)`);
  message.attachments = [{ path: here, name: 'a.png', mediaType: 'image/png' }];
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, `look [a.png](<${here}>) [a.png](<${there}>)`);
  await act(async () => button('Send message now')!.click());
  await vi.waitFor(() =>
    expect(appAction).toHaveBeenLastCalledWith({
      action: 'send_queued',
      id: thread.id,
      request: message.id,
      delivery: 'steer',
      prompt: `look [a.png](<${here}>) [a.png](<${here}>)`,
      attachments: message.attachments,
    }),
  );
  // A chip's thumbnail reads its picture in the thread's folder; a lookup asks of the path alone.
  expect(
    vi
      .mocked(invoke)
      .mock.calls.some(
        ([command, args]) => command === 'read_image' && !('cwd' in (args as object)),
      ),
  ).toBe(false);
});

it('keeps out a file a later edit removed while an earlier save was still finding it', async () => {
  const pathA = `/home/u/.local/share/river-pilot/attachments/${'4'.repeat(64)}.png`;
  const pathB = `/home/u/.local/share/river-pilot/attachments/${'5'.repeat(64)}.png`;
  const a = { path: pathA, name: 'a.png', mediaType: 'image/png' };
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command !== 'read_image') return null;
    if ((args as { path: string }).path === pathB) await gate;
    return { url: 'data:image/png;base64,AQID' };
  });
  const message = held(`go [a.png](<${pathA}>)`);
  message.attachments = [a];
  const { thread } = await mount(true, [message]);
  // The first save links B, which the host is still asked for.
  await act(async () => editButton()!.click());
  await typeInto(editor()!, `go [a.png](<${pathA}>) [b.png](<${pathB}>)`);
  await key(editor()!, 'Enter');
  // The second takes B's link out again, and Send now follows.
  await act(async () => editButton()!.click());
  await typeInto(editor()!, `go [a.png](<${pathA}>)`);
  await key(editor()!, 'Enter');
  await act(async () => button('Send message now')!.click());
  await act(async () => release());
  await vi.waitFor(() =>
    expect(vi.mocked(appAction).mock.lastCall?.[0].action).toBe('send_queued'),
  );
  // Send now goes after both saves, and brings no B back with it.
  expect(JSON.stringify(vi.mocked(appAction).mock.lastCall)).not.toContain(pathB);
  expect(vi.mocked(appAction).mock.lastCall?.[0]).toMatchObject({ id: thread.id });
  const saves = vi
    .mocked(appAction)
    .mock.calls.map(([action]) => action)
    .filter((action) => action.action === 'edit_queued' && 'prompt' in action);
  expect(saves.map((action) => 'attachments' in action && action.attachments)).toEqual([
    [a, { path: pathB, name: 'b.png', mediaType: 'image/png' }],
    [a],
  ]);
});

it('edits on top of the files a pending save left', async () => {
  const pathA = `/home/u/.local/share/river-pilot/attachments/${'d'.repeat(64)}.png`;
  const pathB = `/home/u/.local/share/river-pilot/attachments/${'e'.repeat(64)}.png`;
  const a = { path: pathA, name: 'a.png', mediaType: 'image/png' };
  const b = { path: pathB, name: 'b.png', mediaType: 'image/png' };
  const message = held(`[a.png](<${pathA}>) and [b.png](<${pathB}>)`);
  message.attachments = [a, b];
  // The host takes each call, but its copy has not caught up with the first save.
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, ` and ${chipText('b.png', true)}`, 0);
  await key(editor()!, 'Enter');
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'edit_queued',
    id: thread.id,
    request: message.id,
    prompt: ` and [b.png](<${pathB}>)`,
    attachments: [b],
    editing: false,
  });
  // Removing the other one now leaves neither, rather than bringing the first back.
  await act(async () => editButton()!.click());
  await typeInto(editor()!, ' and ');
  await key(editor()!, 'Enter');
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'edit_queued',
    id: thread.id,
    request: message.id,
    prompt: ' and ',
    attachments: [],
    editing: false,
  });
});

it('opens a row a released client left in its editor, so it never blocks the queue', async () => {
  const { thread } = await mount(false, [{ ...held('left editing'), state: 'editing' }]);
  expect(editor()?.value).toBe('left editing');
  await key(editor()!, 'Escape');
  expect(editor()).toBeNull();
  expect(appAction).toHaveBeenLastCalledWith(
    expect.objectContaining({ action: 'edit_queued', id: thread.id, editing: false }),
  );
});

it('reopens the editor with the edit when the host refuses the save', async () => {
  vi.mocked(appAction)
    .mockImplementationOnce(async () => ({}))
    .mockImplementationOnce(async () => {
      throw new Error('already sending');
    });
  await mount(true, [held('run the benchmarks')]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, 'run them twice');
  await key(editor()!, 'Enter');
  expect(editor()?.value).toBe('run them twice');
  expect(fail).toHaveBeenCalled();
});

it('keeps edits to one message in order across a remount', async () => {
  const message = held('run the benchmarks');
  let opened!: () => void;
  vi.mocked(appAction)
    .mockImplementationOnce(() => new Promise((resolve) => (opened = () => resolve({}))))
    .mockImplementation(async () => ({}));
  await mount(true, [message]);
  await act(async () => editButton()!.click());
  await act(async () => root.unmount());
  root = createRoot(container);
  await mount(true, [{ ...message, state: 'editing' }]);
  await typeInto(editor()!, 'run them twice');
  await key(editor()!, 'Enter');
  expect(appAction).toHaveBeenCalledTimes(1);
  await act(async () => opened());
  expect(appAction).toHaveBeenLastCalledWith(
    expect.objectContaining({ action: 'edit_queued', prompt: 'run them twice', editing: false }),
  );
});

const button = (label: string) =>
  container.querySelector<HTMLButtonElement>(`[aria-label="${label}"]`);

it('sends a message waiting for the turn now, as a steer, and shows it on its way', async () => {
  const message = held('run the benchmarks');
  let delivered!: () => void;
  vi.mocked(appAction).mockImplementationOnce(
    () => new Promise((resolve) => (delivered = () => resolve({}))),
  );
  const { thread } = await mount(true, [message]);
  await act(async () => button('Send message now')!.click());
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'send_queued',
    id: thread.id,
    request: message.id,
    delivery: 'steer',
  });
  const row = container.querySelector('[aria-label="Sent after this turn"] li');
  expect(row?.querySelector('[role="status"]')?.textContent).toBe('Sending…');
  expect(row?.querySelector('button')).toBeNull();
  await act(async () => delivered());
  expect(fail).not.toHaveBeenCalled();
});

it('sends the edited text now, after the edit that opened the editor', async () => {
  const message = held('run the benchmarks');
  let opened!: () => void;
  vi.mocked(appAction)
    .mockImplementationOnce(() => new Promise((resolve) => (opened = () => resolve({}))))
    .mockImplementationOnce(() => new Promise(() => {}));
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, 'run the benchmarks twice');
  await act(async () => button('Send message now')!.click());
  expect(editor()).toBeNull();
  expect(container.querySelector('.after-turn-text')?.textContent).toBe('run the benchmarks twice');
  expect(appAction).toHaveBeenCalledTimes(1);
  await act(async () => opened());
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'send_queued',
    id: thread.id,
    request: message.id,
    delivery: 'steer',
    prompt: 'run the benchmarks twice',
    attachments: [],
  });
});

it('sends the text a pending save shows, even when the host refuses that save', async () => {
  const message = held('run the benchmarks');
  let refuseSave!: () => void;
  vi.mocked(appAction)
    .mockImplementationOnce(async () => ({}))
    .mockImplementationOnce(
      () => new Promise((_, reject) => (refuseSave = () => reject(new Error('reconnecting')))),
    )
    .mockImplementationOnce(() => new Promise(() => {}));
  const { thread } = await mount(true, [message]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, 'run them twice');
  await key(editor()!, 'Enter');
  await act(async () => button('Send message now')!.click());
  await act(async () => refuseSave());
  expect(fail).toHaveBeenCalled();
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'send_queued',
    id: thread.id,
    request: message.id,
    delivery: 'steer',
    prompt: 'run them twice',
    attachments: [],
  });
});

it('reopens the editor with the edit when the host refuses Send now', async () => {
  vi.mocked(appAction)
    .mockImplementationOnce(async () => ({}))
    .mockImplementationOnce(async () => {
      throw new Error('already sending');
    });
  await mount(true, [held('run the benchmarks')]);
  await act(async () => editButton()!.click());
  await typeInto(editor()!, 'run them twice');
  await act(async () => button('Send message now')!.click());
  expect(editor()?.value).toBe('run them twice');
  expect(fail).toHaveBeenCalled();
});

it('sends a row a released client left in its editor', async () => {
  const message = { ...held('left editing'), state: 'editing' as const };
  const { thread } = await mount(false, [message]);
  await act(async () => button('Send message now')!.click());
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'send_queued',
    id: thread.id,
    request: message.id,
    delivery: 'steer',
    prompt: 'left editing',
    attachments: [],
  });
});

it('deletes a message waiting for the turn at once, and brings it back if the host refuses', async () => {
  const message = held('run the benchmarks');
  let refuse!: () => void;
  vi.mocked(appAction).mockImplementationOnce(
    () => new Promise((_, reject) => (refuse = () => reject(new Error('already sending')))),
  );
  const { thread } = await mount(true, [message]);
  await act(async () => button('Delete message sent after this turn')!.click());
  expect(container.querySelector('[aria-label="Sent after this turn"] li')).toBeNull();
  expect(appAction).toHaveBeenLastCalledWith({
    action: 'delete_queued',
    id: thread.id,
    request: message.id,
  });
  await act(async () => refuse());
  expect(container.querySelector('.after-turn-text')?.textContent).toBe('run the benchmarks');
  expect(fail).toHaveBeenCalled();
});

it('offers Send now and Delete only once the host holds the message', async () => {
  await mount(true);
  await type('once you are done, run the benchmarks');
  await press('Tab');
  expect(container.querySelector('[aria-label="Sent after this turn"] li')).not.toBeNull();
  expect(button('Send message now')).toBeNull();
  expect(button('Delete message sent after this turn')).toBeNull();
});

it.each([
  { case: 'a peer request', message: { from: 'peer-thread' } },
  { case: 'a scheduled tick', message: { scheduled: true } },
])(
  'opens $case a released client left in its editor, so it never blocks the queue',
  async ({ message }) => {
    const { thread } = await mount(false, [
      { ...held('left editing'), ...message, state: 'editing' },
    ]);
    expect(editor()?.value).toBe('left editing');
    await key(editor()!, 'Escape');
    expect(appAction).toHaveBeenLastCalledWith(
      expect.objectContaining({ action: 'edit_queued', id: thread.id, editing: false }),
    );
  },
);

it('follows send_after_turn when keybindings.toml rebinds it', async () => {
  await mount(true, [], {
    keybindings: { bindings: { send_after_turn: ['alt+enter'] }, errors: [] },
  });
  await type('once you are done, run the benchmarks');
  expect(await press('Tab')).toBe(false);
  expect(sends()).toEqual([]);
  expect(await press('Enter', { altKey: true })).toBe(true);
  expect(sends()).toMatchObject([
    { prompt: 'once you are done, run the benchmarks', delivery: 'queue' },
  ]);
});

async function mountBusy(config: Partial<Config> = {}, overlay?: ReactNode) {
  const thread = busyThread();
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  await act(async () =>
    root.render(
      <>
        {overlay}
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          config={{ ...defaultConfig, ...config }}
          openPalette={vi.fn()}
        />
      </>,
    ),
  );
}

// A modal that, like Settings, closes on Escape and leaves focus in the composer.
function EscapeModal() {
  const [open, setOpen] = useState(true);
  return open ? <ClosesOnEscape close={() => setOpen(false)} /> : null;
}

function ClosesOnEscape({ close }: { close(): void }) {
  useEscape(true, close);
  return <div role="dialog" aria-label="Settings" />;
}

it('Escape in the message box stops nothing and keeps the draft', async () => {
  await mountBusy();
  await type('half-written steer');
  await press('Escape');
  expect(appAction).not.toHaveBeenCalled();
  expect(sends()).toEqual([]);
  expect(input().value).toBe('half-written steer');
});

it('Escape closes an open completion list and nothing else', async () => {
  await mountBusy();
  await type('/rev');
  expect(container.querySelector('[role="listbox"]')).not.toBeNull();
  await press('Escape');
  expect(container.querySelector('[role="listbox"]')).toBeNull();
  await press('Escape');
  expect(appAction).not.toHaveBeenCalled();
});

it('Escape closes an open modal and leaves the turn running', async () => {
  await mountBusy({}, <EscapeModal />);
  await press('Escape');
  expect(container.querySelector('[role="dialog"]')).toBeNull();
  await press('Escape');
  expect(appAction).not.toHaveBeenCalled();
});

it('Escape sends nothing even when keybindings.toml binds it to send after the turn', async () => {
  await mountBusy({
    sendAfterTurn: { enabled: true },
    keybindings: { bindings: { send_after_turn: ['escape'] }, errors: [] },
  });
  await type('kept for later');
  await press('Escape');
  expect(appAction).not.toHaveBeenCalled();
  expect(sends()).toEqual([]);
  expect(input().value).toBe('kept for later');
});
