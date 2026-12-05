// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, expect, it } from 'vitest';

let style: HTMLStyleElement;
let row: HTMLDivElement;

beforeEach(() => {
  style = document.createElement('style');
  // jsdom has no pointer layout and does not propagate :focus-within.
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8')
    .replaceAll(':hover', '.test-hover')
    .replaceAll(':focus-within', '.test-focus');
  document.head.append(style);
  row = document.createElement('div');
  row.className = 'thread-row';
  row.innerHTML = `
    <button class="thread-select"><span class="thread-indicator"></span>Thread</button>
    <button class="thread-needs-human">2</button>
    <div class="thread-prs"><a href="#pr">PR</a></div>
    <span class="thread-host">Host</span>
    <div class="thread-actions"><button>Pause</button><button>Archive</button></div>
  `;
  document.body.append(row);
});

afterEach(() => {
  row.remove();
  style.remove();
  document.body.classList.remove('sorting');
});

it.each([false, true])(
  'keeps Needs you last as actions appear (PR/host chips: %s)',
  (withChips) => {
    if (!withChips) {
      row.querySelector('.thread-prs')!.remove();
      row.querySelector('.thread-host')!.remove();
    }
    const badge = row.querySelector('.thread-needs-human')!;
    const actions = row.querySelector('.thread-actions')!;
    const ordered = () =>
      [...row.children]
        .sort((a, b) => Number(getComputedStyle(a).order) - Number(getComputedStyle(b).order))
        .map((element) => element.className);
    const expected = [
      'thread-select',
      'thread-actions',
      ...(withChips ? ['thread-prs', 'thread-host'] : []),
      'thread-needs-human',
    ];
    const badgeSize = () => {
      const computed = getComputedStyle(badge);
      return [
        computed.minWidth,
        computed.height,
        computed.padding,
        computed.marginRight,
        computed.flexShrink,
      ];
    };
    expect(badgeSize()).toEqual(['18px', '18px', '0px 4px', '4px', '0']);
    expect(getComputedStyle(row).display).toBe('flex');
    expect(getComputedStyle(actions).visibility).toBe('hidden');
    expect(getComputedStyle(actions).width).toBe('0px');
    expect(ordered()).toEqual(expected);

    for (const state of [['test-hover'], ['test-focus'], ['selected', 'test-hover']]) {
      row.classList.add(...state);
      expect(getComputedStyle(actions).visibility).toBe('visible');
      expect(getComputedStyle(actions).width).toBe('auto');
      expect(ordered()).toEqual(expected);
      expect(badgeSize()).toEqual(['18px', '18px', '0px 4px', '4px', '0']);
      document.body.classList.add('sorting');
      expect(getComputedStyle(actions).visibility).toBe('hidden');
      expect(ordered()).toEqual(expected);
      document.body.classList.remove('sorting');
      row.classList.remove(...state);
    }
  },
);

it('shows a selected row its actions only on hover', () => {
  const actions = row.querySelector('.thread-actions')!;
  row.classList.add('selected');
  expect(getComputedStyle(actions).visibility).toBe('hidden');
  expect(getComputedStyle(actions).width).toBe('0px');
  row.classList.add('test-hover');
  expect(getComputedStyle(actions).visibility).toBe('visible');
  expect(getComputedStyle(actions).width).toBe('auto');
});
