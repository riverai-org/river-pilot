// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { ImportSessions } from '../src/ImportSessions';
import type { ImportCandidate } from '../src/types';

afterEach(() => vi.unstubAllGlobals());

it('searches all sessions beyond the first page and imports the selected match', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const candidates: ImportCandidate[] = Array.from({ length: 205 }, (_, index) => ({
    source: index === 204 ? 'cursor' : 'codex',
    title: index === 204 ? '修复缓存' : `Session ${index}`,
    path: `/sessions/${index}.jsonl`,
    modified: '2026-10-01T12:00:00Z',
    cwd: '/repo',
  }));
  const imported = vi.fn();
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const rows = () => container.querySelectorAll<HTMLButtonElement>('li button');
  try {
    await act(async () =>
      root.render(
        <ImportSessions candidates={candidates} disabled={false} importSession={imported} />,
      ),
    );
    const input = container.querySelector('input')!;
    const search = async (value: string) =>
      act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
          input,
          value,
        );
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
    expect(rows()).toHaveLength(100);
    await act(async () => container.querySelector<HTMLButtonElement>('details > button')!.click());
    expect(rows()).toHaveLength(200);
    await act(async () => container.querySelector<HTMLButtonElement>('details > button')!.click());
    expect(rows()).toHaveLength(205);
    expect(container.querySelector('details > button')).toBeNull();

    for (const query of ['修复缓存', ' CURSOR ', '/sessions/204.jsonl']) {
      await search(query);
      expect(rows()).toHaveLength(1);
      expect(rows()[0].title).toBe(candidates[204].path);
    }
    await act(async () => rows()[0].click());
    expect(imported).toHaveBeenCalledWith(candidates[204]);
    await search('does not exist');
    expect(rows()).toHaveLength(0);
    expect(container.querySelector('[role="status"]')!.textContent).toBe('No matching sessions');
    await search('');
    expect(rows()).toHaveLength(100);

    const enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
    await act(async () => input.dispatchEvent(enter));
    expect(enter.defaultPrevented).toBe(true);
    await act(async () =>
      root.render(<ImportSessions candidates={candidates} disabled importSession={imported} />),
    );
    expect([...rows()].every((row) => row.disabled)).toBe(true);
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
