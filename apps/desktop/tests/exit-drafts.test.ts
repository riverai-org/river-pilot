import { describe, expect, it, vi } from 'vitest';
import { preserveFileDraft } from '../src/fileDrafts';
import { quitAfterSaving, saveBeforeExit } from '../src/quit';
import { installReviewedUpdate } from '../src/updateInstall';

const document = { path: '/repo/notes.md', content: 'saved', hash: 'h' };
const buffer = { text: 'edited in memory', base: document, disk: document };
const full = {
  setItem: () => {
    throw new Error('QuotaExceededError');
  },
  removeItem: () => {},
};
const working = { setItem: () => {}, removeItem: () => {} };

describe('exit with memory-only file drafts', () => {
  it('waits for pending composer persistence before confirming and quitting', async () => {
    let finishSave!: () => void;
    const pending = new Promise<void>((resolve) => {
      finishSave = resolve;
    });
    const flush = vi.fn(async () => pending);
    const confirm = vi.fn(async () => true);
    const quit = vi.fn(async () => {});
    const closing = quitAfterSaving(flush, confirm, quit);
    expect(confirm).not.toHaveBeenCalled();
    expect(quit).not.toHaveBeenCalled();
    finishSave();
    await closing;
    expect(flush).toHaveBeenCalledTimes(2);
    expect(confirm).toHaveBeenCalledOnce();
    expect(quit).toHaveBeenCalledOnce();
  });

  it('keeps the client open when composer persistence fails', async () => {
    const failure = new Error('draft storage unavailable');
    const confirm = vi.fn(async () => true);
    const quit = vi.fn(async () => {});
    await expect(
      quitAfterSaving(
        async () => {
          throw failure;
        },
        confirm,
        quit,
      ),
    ).rejects.toBe(failure);
    expect(confirm).not.toHaveBeenCalled();
    expect(quit).not.toHaveBeenCalled();
  });

  it('refuses quit and update restart until the file draft is durable', async () => {
    expect(preserveFileDraft(document.path, buffer, full)).toMatch(/remain in memory/);
    const flush = vi.fn(async () => {});
    const confirm = vi.fn(async () => true);
    const quit = vi.fn(async () => {});
    await expect(quitAfterSaving(flush, confirm, quit)).rejects.toThrow(document.path);
    expect(confirm).not.toHaveBeenCalled();
    expect(quit).not.toHaveBeenCalled();

    const install = vi.fn(async () => {});
    await expect(
      installReviewedUpdate(
        {
          currentBuildId: 'current',
          development: false,
          available: { buildId: 'build', notes: null },
          phase: 'ready',
          received: 100,
          total: 100,
          error: null,
        },
        { flush: () => saveBeforeExit(flush), install },
      ),
    ).rejects.toThrow(document.path);
    expect(install).not.toHaveBeenCalled();

    expect(preserveFileDraft(document.path, buffer, working)).toBe('');
    await quitAfterSaving(flush, confirm, quit);
    expect(quit).toHaveBeenCalledOnce();
  });

  it('does not block exit for a clean editor whose recovery copy could not be removed', async () => {
    const clean = { ...buffer, text: document.content };
    const failing = { setItem: () => {}, removeItem: full.setItem };
    preserveFileDraft('/repo/clean.md', clean, failing);
    const quit = vi.fn(async () => {});
    await quitAfterSaving(
      async () => {},
      async () => true,
      quit,
    );
    expect(quit).toHaveBeenCalledOnce();
  });
});
