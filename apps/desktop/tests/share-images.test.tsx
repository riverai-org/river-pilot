// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { approvalAsk, ApprovalPanel } from '../src/Approval';
import {
  PEER_ARTIFACT_SHARES_CAPABILITY,
  resetArtifactSharesForTest,
  SHARE_PREVIEW_CAPABILITY,
  type ArtifactShare,
  type ShareImage,
  type ShareImageLeftOut,
} from '../src/artifactShares';
import { Actions, DaemonCapabilities } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { ShareTrigger } from '../src/SharePopover';
import type { Item } from '../src/types';

const mocks = vi.hoisted(() => ({
  workflow:
    vi.fn<
      (threadId: string, operation: string, input?: Record<string, unknown>) => Promise<unknown>
    >(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    mocks.listeners.set(name, handler);
    return () => mocks.listeners.delete(name);
  }),
  emit: vi.fn(),
}));
vi.mock('../src/api', () => ({
  workflow: mocks.workflow,
  backend: vi.fn(async () => ({})),
  act: vi.fn(async () => undefined),
  isLinkError: () => false,
}));
vi.mock('../src/clipboard', () => ({ copyText: vi.fn(async () => undefined) }));

const provider = (id: string, label: string) => ({
  id,
  label,
  audienceKind: 'anyone_with_link',
  audienceLabel: 'Anyone with the link',
  capabilities: { liveUpdates: false, supportsEmailAcl: false },
  status: { kind: 'ready' },
});

const left = (name: string, alt: string, label = 'Gist'): ShareImageLeftOut => ({
  name,
  alt,
  reason: `${label} links can’t include images yet.`,
});

const image = (sha256: string, path: string, overrides: Partial<ShareImage> = {}): ShareImage => ({
  sha256,
  name: path.split('/').at(-1)!,
  alt: `Shot ${sha256}`,
  path,
  elsewhere: false,
  sizeBytes: 100,
  thumbnail: `data:image/png;base64,${sha256}`,
  isNew: true,
  picked: true,
  ...overrides,
});

const elsewhere = { elsewhere: true, picked: false };

const tick = (box: HTMLElement, name: string) =>
  [...box.querySelectorAll('label')]
    .find((label) => label.textContent === name)!
    .querySelector('input')!;

const shared = (overrides: Partial<ArtifactShare>): ArtifactShare => ({
  id: 'share-1',
  host: '',
  threadId: 'thread-1',
  provider: 'gist',
  providerLabel: 'Gist',
  targetKind: 'brief',
  targetRef: 'brief-1',
  title: 'Report',
  url: 'https://share.example.test/1',
  audienceKind: 'anyone_with_link',
  audienceLabel: 'Anyone with the link',
  audienceEmails: [],
  liveSync: false,
  revision: 1,
  sha256: '',
  localChanged: false,
  state: 'active',
  updatedAt: '2026-12-10T10:00:00Z',
  ...overrides,
});

const button = (box: HTMLElement, name: string) =>
  [...box.querySelectorAll('button')].find((candidate) => candidate.textContent === name);

let container: HTMLDivElement;
let root: Root;
/** Answers to `share_preview`, by provider. */
let previews: Record<string, () => Promise<unknown>>;
let linksLoad: boolean;
let shares: ArtifactShare[];
/** Refuses the next link, as when an image changed. */
let refuse: string;
/** What an upload waits for. */
let upload: Promise<void>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  resetArtifactSharesForTest();
  mocks.workflow.mockReset();
  previews = {};
  linksLoad = true;
  shares = [];
  refuse = '';
  upload = Promise.resolve();
  mocks.workflow.mockImplementation(async (_thread, operation, input) => {
    if (operation === 'share_providers')
      return { providers: [provider('gist', 'Gist'), provider('cloud', 'Cloud')] };
    if (operation === 'share_list') {
      if (!linksLoad) return new Promise(() => {});
      return { shares };
    }
    if (operation === 'share_create' || operation === 'share_update') {
      await upload;
      if (refuse) throw new Error(refuse);
      return { share: shared({}) };
    }
    if (operation === 'share_preview') return previews[String(input?.provider)]();
    throw new Error(`unexpected ${operation}`);
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function openBox(capabilities: string[], remote?: string[]) {
  setHostsForTest({
    self: { id: 'here', name: 'this-box' },
    hosts: remote
      ? [
          {
            id: 'there',
            name: 'other-box',
            state: 'connected',
            daemon: { host: 'there', capabilities: remote },
          },
        ]
      : [],
    config: { defaultHost: '', hosts: [] },
  });
  await act(async () => {
    root.render(
      <DaemonCapabilities value={capabilities}>
        <ShareTrigger
          host={remote ? 'there' : undefined}
          threadId="thread-1"
          targetKind="brief"
          targetRef="brief-1"
          title="Report"
        />
      </DaemonCapabilities>,
    );
  });
  await act(async () =>
    container.querySelector<HTMLButtonElement>('button[aria-label="Share"]')!.click(),
  );
  return document.body.querySelector<HTMLElement>('.share-popover')!;
}

const primary = (box: HTMLElement) =>
  box.querySelector<HTMLButtonElement>('.share-actions .primary')!;
const called = (operation: string) =>
  mocks.workflow.mock.calls.filter(([, name]) => name === operation);

describe('images in the Share box', () => {
  it('says which images a link leaves out before it can be created', async () => {
    let answer!: (preview: unknown) => void;
    previews.gist = () => new Promise((resolve) => (answer = resolve));
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(primary(box).disabled).toBe(true);
    expect(primary(box).textContent).toBe('Checking document…');

    await act(async () =>
      answer({
        leftOut: [left('01.png', 'The first screen'), left('02.png', '')],
        paths: [],
      }),
    );
    expect(primary(box).disabled).toBe(false);
    expect(box.textContent).toContain('2 images can’t be included.');
    expect(box.textContent).toContain('shows their descriptions instead');
    const items = [...box.querySelectorAll('.share-left-out li')].map((item) => item.textContent);
    expect(items).toEqual([
      'The first screenGist links can’t include images yet.',
      '02.pngGist links can’t include images yet.',
    ]);
    expect(called('share_preview')).toEqual([
      [
        'thread-1',
        'share_preview',
        {
          provider: 'gist',
          targetKind: 'brief',
          targetRef: 'brief-1',
          title: 'Report',
          images: true,
        },
      ],
    ]);
  });

  it('uploads what the user is shown and leaves ticked', async () => {
    previews.gist = async () => ({
      images: [
        image('a', '~/project/a.png'),
        image('b', '~/project/b.png'),
        image('c', '~/holiday/c.png', elsewhere),
        image('d', '~/holiday/d.png', elsewhere),
      ],
      leftOut: [],
      paths: [],
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    const pictures = [...box.querySelectorAll('.share-images img')];
    expect(pictures.map((picture) => picture.getAttribute('src'))).toEqual(
      ['a', 'b', 'c', 'd'].map((hash) => `data:image/png;base64,${hash}`),
    );
    expect(box.textContent).toContain('2 of 4 images will be uploaded with this document.');
    expect(box.textContent).toContain('Outside this project, in ~/holiday');

    await act(async () => tick(box, 'Shot b').click());
    await act(async () => button(box, 'Include all')!.click());
    expect(button(box, 'Leave all out')).toBeDefined();
    await act(async () => tick(box, 'Shot d').click());
    await act(async () => primary(box).click());
    expect(called('share_create')[0][2]).toMatchObject({
      images: { include: ['a', 'c'], leaveOut: ['b', 'd'] },
    });
  });

  it('shows the images again when one changed since', async () => {
    let hash = 'old';
    const read = async () => ({ images: [image(hash, 'a.png')], leftOut: [], paths: [] });
    previews.gist = read;
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    hash = 'new';
    refuse = 'The images in this document changed since you checked them.';
    await act(async () => primary(box).click());
    expect(box.textContent).toContain(refuse);
    expect(box.querySelector('.share-images img')!.getAttribute('src')).toContain('new');
    refuse = '';
    await act(async () => primary(box).click());
    expect(called('share_create')[1][2]).toMatchObject({ images: { include: ['new'] } });
  });

  it.each([false, true])('locks the ticks while an upload runs (a link exists: %s)', async (is) => {
    shares = is ? [shared({ localChanged: true })] : [];
    const images = [image('a', 'a.png'), image('b', '~/Pictures/b.png', elsewhere)];
    previews.gist = async () => ({ images, leftOut: [], paths: [] });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    const controls = () => [
      ...box.querySelectorAll<HTMLInputElement | HTMLButtonElement>(
        '.share-images input, .share-images button',
      ),
    ];
    expect(controls().map((control) => control.disabled)).toEqual([false, false, false]);
    let finish = () => {};
    upload = new Promise((done) => {
      finish = done;
    });
    refuse = 'GitHub is not reachable';
    await act(async () => (is ? button(box, 'Update link')! : primary(box)).click());
    expect(controls().map((control) => control.disabled)).toEqual([true, true, true]);
    await act(async () => finish());
    expect(controls().map((control) => control.disabled)).toEqual([false, false, false]);
  });

  it('keeps an image out while a failed upload is cleaned up', async () => {
    const images = [image('a', 'a.png'), image('b', 'b.png')];
    previews.gist = async () => ({ images, leftOut: [], paths: [] });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    await act(async () => tick(box, 'Shot b').click());
    // The daemon keeps a link it could not make until its remains are gone.
    const remains = (state: ArtifactShare['state']) => [shared({ state, revision: 0, url: '' })];
    for (const next of [remains('pending_publish'), remains('pending_revoke'), []]) {
      shares = next;
      await act(async () => mocks.listeners.get('river-pilot-resync')!({ payload: undefined }));
    }
    expect(primary(box)).toBeDefined();
    expect(tick(box, 'Shot a').checked).toBe(true);
    expect(tick(box, 'Shot b').checked).toBe(false);
  });

  it('keeps an image out that the user took out, also after a failed upload', async () => {
    previews.gist = async () => ({
      images: [image('a', 'a.png'), image('b', 'b.png')],
      leftOut: [],
      paths: [],
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    await act(async () => tick(box, 'Shot b').click());
    refuse = 'GitHub is not reachable';
    await act(async () => primary(box).click());
    expect(box.textContent).toContain(refuse);
    expect(tick(box, 'Shot b').checked).toBe(false);
    refuse = '';
    await act(async () => primary(box).click());
    expect(called('share_create')[1][2]).toMatchObject({
      images: { include: ['a'], leaveOut: ['b'] },
    });
  });

  it('starts afresh for a new link after one was revoked', async () => {
    previews.gist = async () => ({
      images: [image('a', '~/Pictures/a.jpg', elsewhere)],
      leftOut: [],
      paths: [],
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    const resync = () =>
      act(async () => mocks.listeners.get('river-pilot-resync')!({ payload: undefined }));
    await act(async () => tick(box, 'Shot a').click());
    expect(tick(box, 'Shot a').checked).toBe(true);
    shares = [shared({})];
    await resync();
    expect(box.querySelector('.share-link-images')).not.toBeNull();
    shares = [];
    await resync();
    expect(tick(box, 'Shot a').checked).toBe(false);
  });

  it('does not announce an upload for a link that is up to date', async () => {
    shares = [shared({})];
    const images = [image('a', 'a.png', { isNew: false })];
    previews.gist = async () => ({ images, leftOut: [], paths: [] });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    const list = box.querySelector('.share-link-images')!;
    expect(list.textContent).toContain('Tick the images this link should show.');
    expect(list.textContent).not.toContain('uploaded');
  });

  it('shows what another window picked since', async () => {
    shares = [shared({})];
    previews.gist = async () => ({
      images: [image('a', 'a.png', { isNew: false })],
      leftOut: [],
      paths: [],
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    await act(async () => tick(box, 'Shot a').click());
    expect(tick(box, 'Shot a').checked).toBe(false);
    shares = [shared({ revision: 2 })];
    await act(async () => mocks.listeners.get('river-pilot-resync')!({ payload: undefined }));
    expect(tick(box, 'Shot a').checked).toBe(true);
    expect(button(box, 'Update link')).toBeUndefined();
  });

  it('offers an update when only the images of a document changed', async () => {
    shares = [shared({})];
    previews.gist = async () => ({
      images: [image('a', 'a.png', { isNew: false })],
      leftOut: [],
      paths: [],
      isBehind: true,
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('The latest images aren’t in this link yet.');
    expect(button(box, 'Update link')).toBeDefined();
  });

  it('shows a new image before it goes into a link', async () => {
    shares = [shared({ liveSync: true, liveSyncError: 'An edit shows an image' })];
    previews.gist = async () => ({
      images: [image('a', 'a.png', { isNew: false }), image('b', 'b.png')],
      leftOut: [],
      paths: [],
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.querySelector<HTMLDetailsElement>('.share-link-images')!.open).toBe(true);
    expect(box.textContent).toContain('1 image is new to this link.');
    expect(button(box, 'Retry sync')).toBeUndefined();
    await act(async () => button(box, 'Update link')!.click());
    expect(called('share_update')[0][2]).toEqual({
      id: 'share-1',
      images: { include: ['a', 'b'], leaveOut: [] },
    });
  });

  it('takes an image out of a link that is up to date', async () => {
    shares = [shared({})];
    const known = { isNew: false };
    previews.gist = async () => ({
      images: [image('a', 'a.png', known), image('b', 'b.png', known)],
      leftOut: [],
      paths: [],
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    const list = box.querySelector<HTMLDetailsElement>('.share-link-images')!;
    expect(list.open).toBe(false);
    await act(async () => list.querySelector('summary')!.click());
    expect(list.open).toBe(true);
    expect(button(box, 'Update link')).toBeUndefined();
    await act(async () => tick(box, 'Shot b').click());
    await act(async () => button(box, 'Update link')!.click());
    expect(called('share_update')[0][2]).toEqual({
      id: 'share-1',
      images: { include: ['a'], leaveOut: ['b'] },
    });
  });

  it('shows the project’s own images above those from other folders', async () => {
    previews.gist = async () => ({
      images: [image('a', '~/Pictures/a.jpg', elsewhere), image('b', 'chart.png')],
      leftOut: [],
      paths: [],
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    const groups = [...box.querySelectorAll('.share-image-groups [role="group"]')];
    const names = groups.map((group) => group.getAttribute('aria-label'));
    expect(names).toEqual(['This project', '~/Pictures']);
  });

  it('says what an up-to-date link leaves out, or that it cannot be checked', async () => {
    shares = [shared({})];
    previews.gist = async () => Promise.reject(new Error('The file is gone'));
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('The file is gone');
    previews.gist = async () => ({ images: [], leftOut: [left('a.svg', 'Chart')], paths: [] });
    await act(async () => button(box, 'Try again')!.click());
    expect(box.textContent).toContain('1 image can’t be included.');
    expect(button(box, 'Update link')).toBeUndefined();
  });

  it('looks at the document again when it is edited while the box is open', async () => {
    shares = [shared({})];
    const known = image('a', 'a.png', { isNew: false });
    previews.gist = async () => ({ images: [known], leftOut: [], paths: [] });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(button(box, 'Update link')).toBeUndefined();
    previews.gist = async () => ({ images: [known, image('b', 'b.png')], leftOut: [], paths: [] });
    shares = [shared({ localChanged: true })];
    await act(async () => mocks.listeners.get('river-pilot-resync')!({ payload: undefined }));
    expect(box.textContent).toContain('1 image is new to this link.');
  });

  it('says before the upload that a gist keeps earlier versions', async () => {
    const note = 'Earlier versions stay.';
    mocks.workflow.mockImplementation(async (_thread, operation) => {
      if (operation === 'share_list') return { shares };
      const images = [image('a', '~/Pictures/a.png', elsewhere)];
      if (operation === 'share_preview') return { images, leftOut: [], paths: [] };
      return { providers: [{ ...provider('gist', 'Gist'), historyNote: note }] };
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).not.toContain(note);
    await act(async () => button(box, 'Include it')!.click());
    expect(box.textContent).toContain(note);
    expect(button(box, 'Leave it out')).toBeDefined();
  });

  it('offers an update of a link without images after a lost answer', async () => {
    shares = [shared({})];
    previews.gist = async () => ({ images: [], leftOut: [], paths: [], isBehind: true });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('This link may be out of date.');
    expect(box.textContent).not.toContain('images aren’t in this link');
    expect(button(box, 'Update link')).toBeDefined();
  });

  it('says what stays of earlier versions and what revoking does', async () => {
    shares = [shared({})];
    const notes = { historyNote: 'Earlier versions stay.', revokeNote: 'Deletes the gist.' };
    mocks.workflow.mockImplementation(async (_thread, operation) => {
      if (operation === 'share_list') return { shares };
      if (operation === 'share_preview') return { images: [], leftOut: [], paths: [] };
      return { providers: [{ ...provider('gist', 'Gist'), ...notes }] };
    });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('Earlier versions stay.');
    expect(box.textContent).toContain('Deletes the gist.');
    expect(box.textContent).not.toContain('Stops future access immediately');
  });

  it('asks again for another provider and never shows the last one’s answer', async () => {
    previews.gist = async () => ({ leftOut: [left('01.png', 'Shot')], paths: [] });
    previews.cloud = async () => ({ leftOut: [], paths: [] });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('1 image can’t be included.');
    const select = box.querySelector<HTMLSelectElement>('select[aria-label="Share provider"]')!;
    await act(async () => {
      select.value = 'cloud';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(box.querySelector('.share-left-out')).toBeNull();
    expect(primary(box).disabled).toBe(false);
  });

  it('keeps the link from being created until a failed check is repeated', async () => {
    previews.gist = vi
      .fn<() => Promise<unknown>>()
      .mockRejectedValueOnce(new Error('The document could not be read'))
      .mockResolvedValue({ leftOut: [], paths: [] });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('The document could not be read');
    expect(primary(box).disabled).toBe(true);
    const again = [...box.querySelectorAll('button')].find((b) => b.textContent === 'Try again')!;
    await act(async () => again.click());
    expect(box.textContent).not.toContain('could not be read');
    expect(primary(box).disabled).toBe(false);
  });

  it('never waits forever when the thread is withdrawn while its links load', async () => {
    linksLoad = false;
    previews.gist = async () => Promise.reject(new Error('This thread is private'));
    const all = [PEER_ARTIFACT_SHARES_CAPABILITY, SHARE_PREVIEW_CAPABILITY];
    const box = await openBox(all, all);
    expect(box.textContent).toContain('Checking sharing…');
    const payload = { kind: 'threadDeleted', threadId: 'thread-1', host: 'there' };
    await act(async () => mocks.listeners.get('river-pilot-event')!({ payload }));
    expect(box.textContent).toContain('This thread is private');
    expect(box.textContent).toContain('Try again');
  });

  it.each([
    ['here', [PEER_ARTIFACT_SHARES_CAPABILITY], undefined],
    [
      'here, linked to a newer computer',
      [PEER_ARTIFACT_SHARES_CAPABILITY],
      [PEER_ARTIFACT_SHARES_CAPABILITY, SHARE_PREVIEW_CAPABILITY],
    ],
    [
      'on the linked computer',
      [PEER_ARTIFACT_SHARES_CAPABILITY, SHARE_PREVIEW_CAPABILITY],
      [PEER_ARTIFACT_SHARES_CAPABILITY],
    ],
  ])('says images will not show while an older version runs %s', async (_where, hub, remote) => {
    const box = await openBox(hub, remote);
    expect(box.textContent).toMatch(/Images stored on .* won’t show in the link\./);
    expect(primary(box).disabled).toBe(false);
    expect(called('share_preview')).toEqual([]);
  });

  it('shows every place the document names and sends what was confirmed', async () => {
    const paths = ['/Users/someone/work', '~/notes.md'];
    previews.gist = async () => ({ leftOut: [], paths });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('This document names 2 places on your computers.');
    const listed = [...box.querySelectorAll('.share-paths code')].map((path) => path.textContent);
    expect(listed).toEqual(paths);
    expect(primary(box).textContent).toBe('Create link anyway');
    await act(async () => primary(box).click());
    expect(called('share_create')[0][2]).toMatchObject({ confirmedPaths: paths });
  });

  const held = { liveSync: true, localChanged: true, liveSyncError: 'An edit names a place' };

  it('sends an edit that names a new place only once it is confirmed', async () => {
    shares = [shared(held)];
    previews.gist = async () => ({ leftOut: [], paths: ['/Users/someone/work'] });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('/Users/someone/work');
    expect(box.textContent).toContain('The latest changes aren’t in this link yet.');
    expect(button(box, 'Retry sync')).toBeUndefined();
    await act(async () => button(box, 'Update link anyway')!.click());
    expect(called('share_update')[0][2]).toEqual({
      id: 'share-1',
      confirmedPaths: ['/Users/someone/work'],
    });
  });

  it('updates a link only after the document was checked', async () => {
    shares = [shared({ localChanged: true })];
    let answer: (preview: unknown) => void = () => {};
    previews.gist = () => new Promise((resolve) => (answer = resolve));
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(button(box, 'Checking document…')!.disabled).toBe(true);
    expect(called('share_preview')[0][2]).toMatchObject({
      title: 'Report',
      shareId: 'share-1',
    });
    const chart = {
      name: 'chart.png',
      alt: 'Tides',
      reason: 'Gist links can’t include images yet.',
    };
    await act(async () => answer({ leftOut: [chart], paths: [] }));
    expect(box.textContent!.split('1 image can’t be included.')).toHaveLength(2);
    expect(button(box, 'Update link')!.disabled).toBe(false);
  });

  it('offers another try when a shared document cannot be checked', async () => {
    shares = [shared({ localChanged: true })];
    previews.gist = async () => Promise.reject(new Error('The file is gone'));
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    expect(box.textContent).toContain('The file is gone');
    expect(button(box, 'Update link')).toBeUndefined();
    previews.gist = async () => ({ leftOut: [], paths: [] });
    await act(async () => button(box, 'Try again')!.click());
    expect(button(box, 'Update link')).toBeDefined();
  });

  it('confirms an edit on a linked computer', async () => {
    shares = [shared({ ...held, host: 'there' })];
    previews.gist = async () => ({ leftOut: [], paths: ['/home/someone/work'] });
    const all = [PEER_ARTIFACT_SHARES_CAPABILITY, SHARE_PREVIEW_CAPABILITY];
    const box = await openBox(all, all);
    await act(async () => button(box, 'Update link anyway')!.click());
    expect(called('share_update')[0][2]).toEqual({
      host: 'there',
      id: 'share-1',
      confirmedPaths: ['/home/someone/work'],
    });
  });

  it('updates a link on a linked computer once both can', async () => {
    shares = [shared({ localChanged: true, host: 'there' })];
    previews.gist = async () => ({ leftOut: [], paths: [] });
    const all = [PEER_ARTIFACT_SHARES_CAPABILITY, SHARE_PREVIEW_CAPABILITY];
    const box = await openBox(all, all);
    expect(button(box, 'Update link')).toBeDefined();
    expect(box.textContent).not.toContain('Ask the agent');
  });

  it('keeps the plain update for an edit that names no new place', async () => {
    shares = [shared({ localChanged: true })];
    previews.gist = async () => ({ leftOut: [], paths: [] });
    const box = await openBox([SHARE_PREVIEW_CAPABILITY]);
    await act(async () => button(box, 'Update link')!.click());
    expect(called('share_update')[0][2]).toEqual({ id: 'share-1' });
  });

  it('lists the images on the card that asks for an agent', async () => {
    const item: Item = {
      id: 'approval-1',
      threadId: 'thread-1',
      kind: 'approval',
      state: 'pending',
      text: `share_artifact\n${JSON.stringify({
        op: 'publish',
        targetKind: 'brief',
        targetRef: 'brief-1',
        provider: 'gist',
        providerLabel: 'Gist',
        audienceKind: 'anyone_with_link',
        audienceLabel: 'Anyone with the link',
        imagesLeftOut: [left('01.png', 'The first screen')],
      })}`,
      request: { id: 'request-1', question: false, reason: 'share' },
    };
    expect(approvalAsk(item)).toMatchObject({
      imagesLeftOut: [left('01.png', 'The first screen')],
    });
    await act(async () =>
      root.render(
        <Actions value={{ act: vi.fn(), answer: vi.fn(), explain: vi.fn() }}>
          <ApprovalPanel threadId="thread-1" items={[item]} fail={vi.fn()} />
        </Actions>,
      ),
    );
    expect(container.textContent).toContain('1 image can’t be included.');
    expect(container.textContent).toContain('The first screen');
  });
});
