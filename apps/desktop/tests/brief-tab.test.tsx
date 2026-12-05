// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { RecordPane } from '../src/RecordPane';
import { defaultConfig, type Artifact, type Thread } from '../src/types';
import { OPEN_WORKSPACE_DOCUMENT } from '../src/workspace';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('../src/api', () => ({
  workflow: vi.fn(() => new Promise(() => {})),
  act: vi.fn(() => new Promise(() => {})),
  isLinkError: () => false,
}));

const thread: Thread = {
  id: 'owner',
  title: 'Owner',
  cwd: '/repo',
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

let container: HTMLDivElement;
let root: Root;

async function render() {
  await act(async () =>
    root.render(
      <RecordPane
        save={vi.fn()}
        finish={vi.fn()}
        actionsTarget={document.body as HTMLDivElement}
        config={defaultConfig}
        warps={[]}
        threads={[thread]}
        reveal={() => {}}
        thread={thread}
        openPalette={() => {}}
        fail={() => {}}
        select={() => {}}
        dates={{ from: '', to: '' }}
        setDates={() => {}}
      />,
    ),
  );
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  localStorage.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('styles brief tabs with --brief (not --warning) before and after loading, in light and dark themes', async () => {
  const briefArtifact: Artifact = {
    id: 'brief-loaded',
    threadId: thread.id,
    kind: 'brief',
    title: 'Loaded brief',
    summary: 'Findings',
    text: '# Findings',
    revision: 1,
    at: '2026-12-01T00:00:00Z',
  };
  const planArtifact: Artifact = {
    id: 'plan-loaded',
    threadId: thread.id,
    kind: 'plan',
    title: 'Loaded plan',
    summary: 'Steps',
    text: '# Steps',
    revision: 1,
    at: '2026-12-01T00:00:00Z',
  };
  const listedBrief = {
    id: 'brief-listed',
    threadId: thread.id,
    kind: 'brief' as const,
    title: 'Listed brief',
    summary: 'From index',
    revision: 1,
    at: '2026-12-01T00:00:00Z',
  };
  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plan' && id === briefArtifact.id) return Promise.resolve(briefArtifact);
    if (operation === 'plan' && id === planArtifact.id) return Promise.resolve(planArtifact);
    if (operation === 'plans') return Promise.resolve({ plans: [listedBrief] });
    return new Promise(() => {});
  });

  localStorage.setItem(
    `river-pilot-workspace-${thread.id}`,
    JSON.stringify({
      tabs: [
        { id: 'plans', kind: 'plans' },
        { id: 'briefs', kind: 'briefs' },
        {
          id: `plan:${planArtifact.id}`,
          kind: 'plan',
          threadId: thread.id,
          artifactId: planArtifact.id,
        },
        {
          id: 'plan:brief-pending',
          kind: 'plan',
          threadId: thread.id,
          artifactId: 'brief-pending',
          artifactKind: 'brief',
        },
        {
          id: `plan:${briefArtifact.id}`,
          kind: 'plan',
          threadId: thread.id,
          artifactId: briefArtifact.id,
        },
        { id: `new-plan:${thread.id}`, kind: 'new-plan', threadId: thread.id },
      ],
      active: 'briefs',
      document: '',
    }),
  );

  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    await render();
    const tab = (id: string) => document.getElementById(`tab-${id}`)!.parentElement!;

    expect(tab('plan:brief-pending').classList.contains('brief-tab')).toBe(true);
    expect(tab('plan:brief-pending').classList.contains('plan-tab')).toBe(false);
    expect(document.getElementById('tab-plan:brief-pending')!.textContent).toBe('Brief');

    expect(tab(`plan:${briefArtifact.id}`).classList.contains('brief-tab')).toBe(true);
    expect(tab(`plan:${briefArtifact.id}`).classList.contains('plan-tab')).toBe(false);

    expect(tab(`plan:${planArtifact.id}`).classList.contains('plan-tab')).toBe(true);
    expect(tab(`plan:${planArtifact.id}`).classList.contains('brief-tab')).toBe(false);
    expect(tab(`new-plan:${thread.id}`).classList.contains('plan-tab')).toBe(true);
    expect(tab(`new-plan:${thread.id}`).classList.contains('brief-tab')).toBe(false);
    for (const viewId of ['plans', 'briefs']) {
      expect(tab(viewId).classList.contains('view-tab')).toBe(true);
      expect(tab(viewId).classList.contains('plan-tab')).toBe(false);
      expect(tab(viewId).classList.contains('brief-tab')).toBe(false);
    }

    // Opening a brief in a new tab from the Briefs list styles that tab with --brief.
    const openNewTab = container.querySelector<HTMLButtonElement>(
      `button[aria-label="Open ${listedBrief.title} in new tab"]`,
    )!;
    await act(async () => openNewTab.click());
    expect(tab(`plan:${listedBrief.id}`).classList.contains('brief-tab')).toBe(true);
    expect(tab(`plan:${listedBrief.id}`).classList.contains('plan-tab')).toBe(false);
    expect(tab(`plan:${listedBrief.id}`).classList.contains('active')).toBe(true);
    expect(document.getElementById(`tab-plan:${listedBrief.id}`)!.textContent).toBe(
      listedBrief.title,
    );

    await act(async () => {
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: { document: 'brief:brief-created', threadId: thread.id },
        }),
      );
    });
    expect(tab('plan:brief-created').classList.contains('brief-tab')).toBe(true);
    expect(tab('plan:brief-created').classList.contains('plan-tab')).toBe(false);

    const seenBriefColors = new Set<string>();
    for (const theme of ['light', 'dark'] as const) {
      if (theme === 'dark') document.documentElement.dataset.theme = 'dark';
      else delete document.documentElement.dataset.theme;
      const rootStyle = getComputedStyle(document.documentElement);
      const briefColor = rootStyle.getPropertyValue('--brief').trim();
      const warningColor = rootStyle.getPropertyValue('--warning').trim();
      expect(briefColor).not.toBe('');
      expect(briefColor).not.toBe(warningColor);
      seenBriefColors.add(briefColor);
      expect(getComputedStyle(tab(`plan:${listedBrief.id}`)).color).toBe('var(--brief)');
      expect(getComputedStyle(tab('plan:brief-created')).color).toBe('var(--brief)');
      expect(getComputedStyle(tab('plan:brief-created')).boxShadow).toBe('none');
      expect(getComputedStyle(tab(`plan:${planArtifact.id}`)).color).toBe('var(--warning)');
    }
    expect(seenBriefColors.size).toBe(2);
  } finally {
    delete document.documentElement.dataset.theme;
    style.remove();
  }
});
