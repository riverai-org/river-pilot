// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { buildCommands } from '../src/commands';
import { DebugPanel, type NextMessageDebugSnapshot } from '../src/DebugPanel';
import {
  clearDraftSuggestionDebug,
  showInlineTabStatus,
  suggestMyNextMessage,
} from '../src/draftSuggestion';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const THREAD: Thread = {
  id: 'thread-1',
  title: 'Review River Pilot',
  cwd: '/tmp/repo',
  model: 'gpt-6-astra',
  effort: 'high',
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
  rev: 1,
  host: 'local',
};

const CONFIG = defaultConfig;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
    clear: () => storage.clear(),
  });
  clearDraftSuggestionDebug();
  vi.mocked(invoke).mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe('dev-only Debug commands and Next-Message Inspector', () => {
  it('exposes Debug commands in dev builds and omits them in release builds', () => {
    const base = {
      config: CONFIG,
      thread: THREAD,
      split: false,
      openSettings: vi.fn(),
      refreshThread: vi.fn(),
      refreshAll: vi.fn(),
      stopAll: vi.fn(),
    };
    const release = buildCommands({ ...base, devDebug: false });
    expect(release.filter((cmd) => cmd.group === 'Debug')).toEqual([]);

    const openNextMessageDebug = vi.fn();
    const toggleInlineTabStatus = vi.fn();
    const dev = buildCommands({
      ...base,
      devDebug: true,
      openNextMessageDebug,
      toggleInlineTabStatus,
    });
    const debugCmds = dev.filter((cmd) => cmd.group === 'Debug');
    expect(debugCmds.map((cmd) => cmd.id)).toEqual([
      'debug:next-message',
      'debug:inline-tab-status',
    ]);
    debugCmds[0].run();
    debugCmds[1].run();
    expect(openNextMessageDebug).toHaveBeenCalledOnce();
    expect(toggleInlineTabStatus).toHaveBeenCalledOnce();
  });

  it('renders host diagnostics, recent prefetch entries, inline pill toggle, and manual regenerate', async () => {
    suggestMyNextMessage.set('on');
    const snapshot: NextMessageDebugSnapshot = {
      host: 'local',
      configuredModel: 'gpt-6-luna',
      cacheCount: 2,
      cacheLimit: 64,
      prefetchInFlight: 0,
      prefetchLimit: 2,
      thread: {
        threadId: THREAD.id,
        replySeq: 42,
        phase: 'ready',
        trigger: 'prefetch',
        cacheHit: true,
        model: 'gpt-6-luna',
        provider: 'openai',
        startedAt: '2026-12-01T04:00:00.000Z',
        completedAt: '2026-12-01T04:00:00.320Z',
        latencyMs: 320,
        stateFlags: {
          hasUnbuiltPlan: true,
          skippedDecision: false,
          requestHasImages: false,
          requestHasAttachments: false,
        },
        previewText: 'Start implementing the plan.',
        updatedSeq: 2,
      },
      recent: [
        {
          threadId: THREAD.id,
          replySeq: 42,
          phase: 'ready',
          trigger: 'prefetch',
          cacheHit: true,
          model: 'gpt-6-luna',
          provider: 'openai',
          startedAt: '2026-12-01T04:00:00.000Z',
          completedAt: '2026-12-01T04:00:00.320Z',
          latencyMs: 320,
          previewText: 'Start implementing the plan.',
          updatedSeq: 2,
        },
        {
          threadId: 'thread-2',
          phase: 'ineligible',
          reason: 'pending_pr_checks',
          trigger: 'prefetch',
          cacheHit: false,
          model: 'gpt-6-luna',
          startedAt: '2026-12-01T03:59:00.000Z',
          completedAt: '2026-12-01T03:59:00.001Z',
          latencyMs: 1,
          updatedSeq: 1,
        },
      ],
    };
    vi.mocked(invoke).mockResolvedValue(snapshot);

    const close = vi.fn();
    await act(async () => {
      root.render(<DebugPanel thread={THREAD} threads={[THREAD]} close={close} />);
    });

    expect(invoke).toHaveBeenCalledWith('next_message_debug', {
      threadId: THREAD.id,
      refresh: false,
    });
    const dialog = document.body.querySelector<HTMLElement>('.debug-panel')!;
    expect(dialog.textContent).toContain('gpt-6-luna');
    expect(dialog.textContent).toContain('2/64');
    expect(dialog.textContent).toContain('Start implementing the plan.');
    expect(dialog.textContent).toContain('pending_pr_checks');
    expect(dialog.textContent).toContain('hasUnbuiltPlan');

    // Toggle inline composer pill preference.
    const toggle = dialog.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(toggle.checked).toBe(false);
    await act(async () => {
      toggle.click();
    });
    expect(showInlineTabStatus.get()).toBe('on');

    // Click Regenerate now -> sends refresh: true.
    const refreshButton = [...dialog.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('Regenerate now'),
    )!;
    await act(async () => {
      refreshButton.click();
    });
    expect(invoke).toHaveBeenCalledWith('next_message_debug', {
      threadId: THREAD.id,
      refresh: true,
    });
  });

  it('moves focus into the inspector, traps Tab inside it, and restores focus on close', async () => {
    vi.mocked(invoke).mockResolvedValue({
      host: 'local',
      configuredModel: 'gpt-6-luna',
      cacheCount: 0,
      cacheLimit: 64,
      prefetchEnabled: true,
      prefetchInFlight: 0,
      prefetchLimit: 2,
      thread: null,
      recent: [],
    } satisfies NextMessageDebugSnapshot);

    const composer = document.createElement('textarea');
    document.body.append(composer);
    composer.focus();
    expect(document.activeElement).toBe(composer);

    const composerKey = vi.fn();
    composer.addEventListener('keydown', composerKey);

    try {
      await act(async () => {
        root.render(<DebugPanel thread={THREAD} threads={[THREAD]} close={vi.fn()} />);
      });
      const dialog = document.body.querySelector<HTMLElement>('.debug-panel')!;
      expect(dialog.contains(document.activeElement)).toBe(true);
      expect(document.activeElement).not.toBe(composer);

      // Tabbing backwards from the first focusable element wraps to the last focusable inside the modal.
      const focusables = [...dialog.querySelectorAll<HTMLElement>('button:not(:disabled), input')];
      focusables[0].focus();
      await act(async () => {
        focusables[0].dispatchEvent(
          new KeyboardEvent('keydown', {
            key: 'Tab',
            shiftKey: true,
            bubbles: true,
            cancelable: true,
          }),
        );
      });
      expect(document.activeElement).toBe(focusables[focusables.length - 1]);

      // Tabbing forwards from the last focusable wraps back to the first inside the modal.
      await act(async () => {
        focusables[focusables.length - 1].dispatchEvent(
          new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }),
        );
      });
      expect(document.activeElement).toBe(focusables[0]);
      expect(composerKey).not.toHaveBeenCalled();

      // Closing restores focus to the previous element.
      await act(async () => {
        root.render(null);
      });
      expect(document.activeElement).toBe(composer);
    } finally {
      composer.remove();
    }
  });
});
