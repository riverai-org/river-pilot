import { useEffect } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, expect, it, vi } from 'vitest';
import { Palette } from '../src/Palette';
import { defaultConfig } from '../src/types';

vi.mock('react', async (original) => ({
  ...(await original<typeof import('react')>()),
  useEffect: vi.fn(),
}));
vi.mock('../src/api', () => ({ backend: vi.fn(async () => ({ models: [] })) }));

afterEach(() => {
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it.each([
  { start: 6, end: 6, direction: 'none' },
  { start: 2, end: 6, direction: 'backward' },
])('restores the prompt selection $start–$end without scrolling', ({ start, end, direction }) => {
  const prompt = {
    value: 'beforeafter',
    selectionStart: start,
    selectionEnd: end,
    selectionDirection: direction,
    focus: vi.fn(() => {
      prompt.selectionStart = prompt.value.length;
      prompt.selectionEnd = prompt.value.length;
    }),
    setSelectionRange: vi.fn((start: number, end: number, direction: string) => {
      prompt.selectionStart = start;
      prompt.selectionEnd = end;
      prompt.selectionDirection = direction;
    }),
  };
  const querySelector = vi.fn(() => prompt);
  vi.stubGlobal('document', { querySelector });
  vi.stubGlobal('localStorage', { getItem: () => null });
  renderToStaticMarkup(
    <Palette
      config={defaultConfig}
      current="gpt-5.5"
      currentEffort="high"
      currentWindow={0}
      recent={[]}
      choose={vi.fn()}
      close={vi.fn()}
    />,
  );
  const cleanup = vi.mocked(useEffect).mock.calls[0][0]();
  expect(prompt.focus).not.toHaveBeenCalled();
  expect(typeof cleanup).toBe('function');
  if (typeof cleanup !== 'function') throw new Error('Palette has no unmount cleanup');
  cleanup();
  // The focused pane's message box: a split view shows two.
  expect(querySelector).toHaveBeenCalledWith(
    '.thread-pane[data-focused] textarea[aria-label="Message"]',
  );
  expect(prompt.focus).toHaveBeenCalledExactlyOnceWith({ preventScroll: true });
  expect(prompt.selectionStart).toBe(start);
  expect(prompt.selectionEnd).toBe(end);
  expect(prompt.selectionDirection).toBe(direction);
});
