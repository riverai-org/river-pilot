import { describe, expect, it, vi } from 'vitest';
import { quitAfterSaving } from '../src/quit';

describe('quitAfterSaving', () => {
  it.each([1, 2])(
    'keeps the app open when draft flush %s fails and allows retry',
    async (failure) => {
      let draft = 'unsaved work';
      let calls = 0;
      const flush = vi.fn(async () => {
        if (++calls === failure) throw new Error('disk full');
        draft = '';
      });
      const confirm = vi.fn(async () => {
        draft = 'newer work';
        return true;
      });
      const quit = vi.fn(async () => {});
      await expect(quitAfterSaving(flush, confirm, quit)).rejects.toThrow('disk full');
      expect(draft).not.toBe('');
      expect(quit).not.toHaveBeenCalled();
      await quitAfterSaving(flush, confirm, quit);
      expect(draft).toBe('');
      expect(quit).toHaveBeenCalledOnce();
    },
  );

  it('does not quit when confirmation is declined', async () => {
    const flush = vi.fn(async () => {});
    const quit = vi.fn(async () => {});
    await quitAfterSaving(flush, async () => false, quit);
    expect(flush).toHaveBeenCalledOnce();
    expect(quit).not.toHaveBeenCalled();
  });

  it('saves drafts edited during confirmation before quitting', async () => {
    const order: string[] = [];
    await quitAfterSaving(
      async () => {
        order.push('save');
      },
      async () => {
        order.push('confirm');
        return true;
      },
      async () => {
        order.push('quit');
      },
    );
    expect(order).toEqual(['save', 'confirm', 'save', 'quit']);
  });
});
