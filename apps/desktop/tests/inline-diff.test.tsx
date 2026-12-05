// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { diffLines, InlineDiff } from '../src/InlineDiff';

const kinds = (before: string, after: string) =>
  diffLines(before, after).map((line) => `${line.kind[0]} ${line.text}`.trimEnd());

describe('diffLines', () => {
  it('keeps unchanged lines aligned around a replaced line', () => {
    expect(kinds('a\nb\nc\n', 'a\nB\nc\n')).toEqual(['s a', 'd b', 'a B', 's c']);
  });

  it('aligns lines the two sides share inside the changed region', () => {
    expect(kinds('one\nkeep\ntwo', 'uno\nkeep\ndos')).toEqual([
      'd one',
      'a uno',
      's keep',
      'd two',
      'a dos',
    ]);
  });

  it('shows a new text as added and an emptied one as removed', () => {
    expect(kinds('', 'x\ny')).toEqual(['a x', 'a y']);
    expect(kinds('x\ny', '')).toEqual(['d x', 'd y']);
    expect(kinds('same', 'same')).toEqual([]);
  });

  it('leaves out unchanged lines far from a change and marks the gap between changes', () => {
    const before = [...Array(30).keys()].map((index) => `line ${index}`);
    const after = before.map((line, index) => (index === 2 || index === 25 ? `${line}!` : line));
    const diff = diffLines(before.join('\n'), after.join('\n'));
    expect(diff.filter((line) => line.kind === 'gap')).toHaveLength(1);
    expect(diff.filter((line) => line.kind === 'same')).toHaveLength(2 + 3 + 3 + 3);
    expect(diff.at(-1)).toEqual({ kind: 'same', text: 'line 28' });
  });

  it('still shows every changed line of texts too large to align', () => {
    const before = [...Array(600).keys()].map((index) => `old ${index}`).join('\n');
    const after = [...Array(600).keys()].map((index) => `new ${index}`).join('\n');
    const diff = diffLines(before, after);
    expect(diff.filter((line) => line.kind === 'del')).toHaveLength(600);
    expect(diff.filter((line) => line.kind === 'add')).toHaveLength(600);
  });
});

describe('InlineDiff', () => {
  let container: HTMLDivElement;
  let root: Root;
  beforeEach(() => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    container = document.createElement('div');
    document.body.append(container);
    root = createRoot(container);
  });
  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  it('folds a long diff to its first lines until asked for the rest', async () => {
    const after = [...Array(12).keys()].map((index) => `line ${index}`).join('\n');
    await act(async () => root.render(<InlineDiff before="" after={after} limit={5} />));
    const rows = () => container.querySelectorAll('.diff-line');
    const more = container.querySelector<HTMLButtonElement>('.diff-more')!;
    expect(rows()).toHaveLength(5);
    expect(more.getAttribute('aria-expanded')).toBe('false');
    await act(async () => more.click());
    expect(rows()).toHaveLength(12);
    expect(more.getAttribute('aria-expanded')).toBe('true');
    await act(async () => more.click());
    expect(rows()).toHaveLength(5);
  });

  it('offers no expander for a diff within the limit and counts each side', async () => {
    await act(async () => root.render(<InlineDiff before={'a\nb'} after={'a\nc\nd'} />));
    expect(container.querySelector('.diff-more')).toBeNull();
    expect(container.querySelectorAll('.diff-line.add')).toHaveLength(2);
    expect(container.querySelectorAll('.diff-line.del')).toHaveLength(1);
    expect(container.querySelector('.diff-added')?.textContent).toBe('+2');
    expect(container.querySelector('.diff-removed')?.textContent).toBe('−1');
  });
});

it('a small edit before a long unchanged tail diffs in linear time', () => {
  const tail = Array.from({ length: 200_000 }, (_, index) => `line ${index}`).join('\n');
  const started = performance.now();
  const diff = diffLines(`old\n${tail}`, `new\n${tail}`);
  expect(performance.now() - started).toBeLessThan(1000);
  expect(diff.map((line) => line.kind)).toEqual(['del', 'add', 'same', 'same', 'same']);
});
