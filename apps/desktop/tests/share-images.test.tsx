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

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  resetArtifactSharesForTest();
  mocks.workflow.mockReset();
  previews = {};
  linksLoad = true;
  shares = [];
  mocks.workflow.mockImplementation(async (_thread, operation, input) => {
    if (operation === 'share_providers')
      return { providers: [provider('gist', 'Gist'), provider('cloud', 'Cloud')] };
    if (operation === 'share_list') {
      if (!linksLoad) return new Promise(() => {});
      return { shares };
    }
    if (operation === 'share_create' || operation === 'share_update') return { share: shared({}) };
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
        { provider: 'gist', targetKind: 'brief', targetRef: 'brief-1', title: 'Report' },
      ],
    ]);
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
    expect(box.textContent).toContain('The latest edit isn’t in this link yet.');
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
    expect(box.textContent).toContain('1 image can’t be included.');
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
