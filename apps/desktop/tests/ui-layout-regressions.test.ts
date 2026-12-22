// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, expect, it } from 'vitest';

let styles: HTMLStyleElement[] = [];

function loadCss(...files: string[]) {
  for (const file of files) {
    const sheet = document.createElement('style');
    sheet.textContent = readFileSync(file, 'utf8');
    document.head.append(sheet);
    styles.push(sheet);
  }
}

beforeEach(() => {
  document.body.innerHTML = '';
});

afterEach(() => {
  for (const sheet of styles) sheet.remove();
  styles = [];
  document.body.innerHTML = '';
});

it('gives sidebar Backlog and Retired toggles symmetric vertical padding, rounded corners, and no top border across themes without altering status-board headings', () => {
  loadCss('src/style.css', 'src/themes.css', 'src/sortie.css');
  document.body.innerHTML = `
    <aside class="sidebar">
      <nav>
        <button class="section-toggle">Backlog</button>
      </nav>
    </aside>
    <section class="status-board">
      <h2 class="section-heading">
        <button class="section-toggle">Hosts</button>
      </h2>
    </section>
  `;
  const toggle = document.querySelector<HTMLButtonElement>('.sidebar .section-toggle')!;
  const boardToggle = document.querySelector<HTMLButtonElement>(
    '.status-board .section-heading .section-toggle',
  )!;
  for (const [palette, radius] of [
    ['mac', '6px'],
    ['sakura', '6px'],
    ['clearwater', '10px'],
    ['sortie', '4px'],
  ] as const) {
    document.documentElement.dataset.palette = palette;
    const style = getComputedStyle(toggle);
    expect(style.paddingTop).toBe(style.paddingBottom);
    expect(parseFloat(style.paddingTop)).toBeGreaterThanOrEqual(8);
    expect(style.borderRadius).toBe(radius);
    expect(parseFloat(style.borderTopWidth)).toBe(0);
  }
  delete document.documentElement.dataset.palette;
  // Status-board headings keep their compact 3px vertical padding.
  expect(getComputedStyle(boardToggle).paddingTop).toBe('3px');
  expect(getComputedStyle(boardToggle).paddingBottom).toBe('3px');
});

it('uses a wider scrollbar track and reserves the same width beside the transcript', () => {
  loadCss('src/style.css');
  document.body.innerHTML = '<div class="transcript-scroll"></div>';
  const root = getComputedStyle(document.documentElement);
  const size = parseFloat(root.getPropertyValue('--scrollbar-size'));
  const inset = parseFloat(root.getPropertyValue('--scrollbar-inset'));
  expect(size).toBeGreaterThanOrEqual(10);
  // Visible thumb width (size - 2 * inset) is at least 6px instead of 4px.
  expect(size - 2 * inset).toBeGreaterThanOrEqual(6);
  const scroll = document.querySelector<HTMLElement>('.transcript-scroll')!;
  expect(getComputedStyle(scroll).paddingRight).toBe('var(--scrollbar-size)');
});

it('keeps model palette list rows free of :has() hover triggers and reserves stable scrollbar gutters', () => {
  loadCss('src/style.css');
  document.body.innerHTML = `
    <div class="palette model-palette">
      <div class="palette-body">
        <div class="palette-list">
          <ul role="listbox">
            <li role="option" class="promoted"><strong>Free model</strong></li>
          </ul>
        </div>
      </div>
    </div>
  `;
  const listWrap = document.querySelector<HTMLElement>('.palette-list')!;
  const list = document.querySelector<HTMLElement>('ul[role="listbox"]')!;
  const strong = document.querySelector<HTMLElement>('li.promoted strong')!;
  expect(getComputedStyle(listWrap).minWidth).toBe('0px');
  expect(getComputedStyle(list).overflowX).toBe('hidden');
  expect(getComputedStyle(list).scrollbarGutter).toBe('stable');
  expect(getComputedStyle(strong).overflowWrap).toBe('anywhere');
  // Verify the stylesheet does not use `:has(.model-free)` on `li`, which WebKit re-checks on hover.
  const rules = [...document.styleSheets].flatMap((sheet) =>
    [...sheet.cssRules].map((rule) => rule.cssText),
  );
  expect(rules.some((text) => text.includes('li:has(.model-free)'))).toBe(false);
});

it('bounds decision dock context height and keeps the scroll cue in the header out of the list overlay', () => {
  loadCss('src/decisionDock.css');
  document.body.innerHTML = `
    <section class="decision-dock">
      <div class="dock-header" data-has-hint>
        <button class="dock-heading">1 decision</button>
        <button class="dock-scroll-hint">Scroll down to answer</button>
      </div>
      <ul class="dock-body">
        <li class="dock-row" data-open>
          <div class="dock-detail">
            <div class="dock-context"></div>
          </div>
        </li>
      </ul>
    </section>
  `;
  const context = document.querySelector<HTMLElement>('.dock-context')!;
  const hint = document.querySelector<HTMLElement>('.dock-scroll-hint')!;
  const style = getComputedStyle(context);
  expect(style.maxHeight).not.toBe('none');
  expect(style.overflowY).toBe('auto');
  expect(getComputedStyle(hint).position).not.toBe('absolute');
});
