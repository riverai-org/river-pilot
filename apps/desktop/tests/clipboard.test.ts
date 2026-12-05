import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const native = vi.hoisted(() => ({ writeText: vi.fn(), writeHtml: vi.fn() }));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => native);

beforeEach(() => {
  vi.resetModules();
  vi.stubEnv('VITE_DESKTOP_TEST', '0');
  native.writeText.mockReset();
  native.writeText.mockResolvedValue(undefined);
  native.writeHtml.mockReset();
  native.writeHtml.mockResolvedValue(undefined);
});
afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});

describe('clipboard', () => {
  it('copies through the native bridge without browser clipboard access', async () => {
    vi.stubGlobal('navigator', {});
    const { copyText } = await import('../src/clipboard');
    await copyText('/worktrees/project');
    expect(native.writeText).toHaveBeenCalledExactlyOnceWith('/worktrees/project');
  });

  it('copies rich HTML + plain text through the native bridge without browser clipboard access', async () => {
    vi.stubGlobal('navigator', {});
    const { copyRichText } = await import('../src/clipboard');
    await copyRichText('**hello**', '<p><strong>hello</strong></p>');
    expect(native.writeHtml).toHaveBeenCalledExactlyOnceWith(
      '<p><strong>hello</strong></p>',
      '**hello**',
    );
    expect(native.writeText).not.toHaveBeenCalled();
  });

  it('delegates copyRichText without html to copyText', async () => {
    vi.stubGlobal('navigator', {});
    const { copyRichText } = await import('../src/clipboard');
    await copyRichText('plain only');
    expect(native.writeText).toHaveBeenCalledExactlyOnceWith('plain only');
    expect(native.writeHtml).not.toHaveBeenCalled();
  });

  it('falls back to navigator.clipboard.write with ClipboardItem when native writeHtml fails', async () => {
    native.writeHtml.mockRejectedValue(new Error('native html unsupported'));
    const written: unknown[] = [];
    class FakeClipboardItem {
      constructor(public readonly items: Record<string, Blob>) {}
    }
    vi.stubGlobal('ClipboardItem', FakeClipboardItem);
    vi.stubGlobal('navigator', {
      clipboard: {
        write: vi.fn(async (items: unknown[]) => {
          written.push(...items);
        }),
      },
    });
    const { copyRichText } = await import('../src/clipboard');
    await copyRichText('**bold**', '<p><strong>bold</strong></p>');
    expect(written).toHaveLength(1);
    const entry = written[0] as FakeClipboardItem;
    expect(await entry.items['text/plain'].text()).toBe('**bold**');
    expect(await entry.items['text/html'].text()).toBe('<p><strong>bold</strong></p>');
  });

  it('falls back to execCommand copy event when both native writeHtml and ClipboardItem are unavailable', async () => {
    native.writeHtml.mockRejectedValue(new Error('native html unsupported'));
    vi.stubGlobal('ClipboardItem', undefined);
    vi.stubGlobal('navigator', {});

    const captured = new Map<string, string>();
    const listeners = new Set<(event: ClipboardEvent) => void>();
    const scratchNodes: unknown[] = [];
    const fakeDocument = {
      body: {
        append: (node: unknown) => scratchNodes.push(node),
      },
      createElement: () => ({
        textContent: '',
        style: { cssText: '' },
        remove: vi.fn(),
      }),
      createRange: () => ({ selectNodeContents: vi.fn() }),
      getSelection: () => ({
        rangeCount: 0,
        removeAllRanges: vi.fn(),
        addRange: vi.fn(),
      }),
      addEventListener: (_type: string, fn: (event: ClipboardEvent) => void) => listeners.add(fn),
      removeEventListener: (_type: string, fn: (event: ClipboardEvent) => void) =>
        listeners.delete(fn),
      execCommand: vi.fn((command: string) => {
        if (command !== 'copy') return false;
        const event = {
          preventDefault: vi.fn(),
          stopImmediatePropagation: vi.fn(),
          clipboardData: {
            setData: (type: string, value: string) => captured.set(type, value),
          },
        } as unknown as ClipboardEvent;
        for (const listener of listeners) listener(event);
        return true;
      }),
    };
    vi.stubGlobal('document', fakeDocument);

    const { copyRichText } = await import('../src/clipboard');
    await copyRichText('**fallback**', '<p><strong>fallback</strong></p>');
    expect(fakeDocument.execCommand).toHaveBeenCalledExactlyOnceWith('copy');
    expect(captured.get('text/plain')).toBe('**fallback**');
    expect(captured.get('text/html')).toBe('<p><strong>fallback</strong></p>');
    expect(listeners.size).toBe(0);
  });

  it('propagates native clipboard failures when no fallback succeeds', async () => {
    const error = new Error('Clipboard unavailable');
    native.writeText.mockRejectedValue(error);
    native.writeHtml.mockRejectedValue(error);
    vi.stubGlobal('navigator', {});
    vi.stubGlobal('ClipboardItem', undefined);
    const { copyRichText, copyText } = await import('../src/clipboard');
    await expect(copyText('branch')).rejects.toBe(error);
    await expect(copyRichText('**branch**', '<p><strong>branch</strong></p>')).rejects.toBe(error);
  });

  it('keeps desktop test copies in memory without calling native clipboard and clears stale html on copyText', async () => {
    vi.stubEnv('VITE_DESKTOP_TEST', '1');
    vi.stubGlobal('window', {});
    const { copyRichText, copyText } = await import('../src/clipboard');
    await copyRichText('**rich**', '<p><strong>rich</strong></p>');
    expect(window.__riverPilotClipboard).toBe('**rich**');
    expect(window.__riverPilotClipboardHtml).toBe('<p><strong>rich</strong></p>');
    expect(native.writeHtml).not.toHaveBeenCalled();

    await copyText('test-only clipboard');
    expect(window.__riverPilotClipboard).toBe('test-only clipboard');
    expect(window.__riverPilotClipboardHtml).toBeUndefined();
    expect(native.writeText).not.toHaveBeenCalled();
  });
});
