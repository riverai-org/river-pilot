// @vitest-environment jsdom
import { globSync, readFileSync } from 'node:fs';
import { relative, resolve } from 'node:path';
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

const STRUCTURAL_INDEX_PSEUDO =
  /:(?:nth-child|nth-last-child|nth-of-type|nth-last-of-type|first-child|last-child|only-child|first-of-type|last-of-type|only-of-type)\b/i;

/** Strips CSS comments outside string literals, preserving string contents verbatim. */
function stripCssComments(css: string): string {
  let out = '';
  let quote = '';
  for (let index = 0; index < css.length; index++) {
    const char = css[index];
    if (quote) {
      out += char;
      if (char === '\\' && index + 1 < css.length) out += css[++index];
      else if (char === quote) quote = '';
      continue;
    }
    if (char === '"' || char === "'") {
      quote = char;
      out += char;
      continue;
    }
    if (char === '/' && css[index + 1] === '*') {
      const end = css.indexOf('*/', index + 2);
      if (end === -1) break;
      const prev = out.at(-1) ?? '';
      const next = css[end + 2] ?? '';
      if (/[a-zA-Z0-9_-]/.test(prev) && /[a-zA-Z0-9_-]/.test(next)) out += ' ';
      index = end + 1;
      continue;
    }
    out += char;
  }
  return out;
}

/** Splits `text` on top-level `delimiter` characters outside parens, brackets, and quotes. */
function splitTopLevel(text: string, isDelimiter: (char: string) => boolean): string[] {
  const parts: string[] = [];
  let depthParen = 0;
  let depthBracket = 0;
  let quote = '';
  let start = 0;
  for (let index = 0; index < text.length; index++) {
    const char = text[index];
    if (quote) {
      if (char === '\\') index++;
      else if (char === quote) quote = '';
      continue;
    }
    if (char === '"' || char === "'") {
      quote = char;
      continue;
    }
    if (char === '(') depthParen++;
    else if (char === ')') depthParen = Math.max(0, depthParen - 1);
    else if (char === '[') depthBracket++;
    else if (char === ']') depthBracket = Math.max(0, depthBracket - 1);
    else if (depthParen === 0 && depthBracket === 0 && isDelimiter(char)) {
      const piece = text.slice(start, index).trim();
      if (piece) parts.push(piece);
      start = index + 1;
    }
  }
  const tail = text.slice(start).trim();
  if (tail) parts.push(tail);
  return parts;
}

interface CompoundSummary {
  qualified: boolean;
  expensive: boolean;
}

/** Summarizes a single compound selector, including nested `:is()` / `:where()` / `:not()` lists. */
function inspectCompound(compound: string): CompoundSummary {
  let depthParen = 0;
  let depthBracket = 0;
  let quote = '';
  let top = '';
  let hasAttr = false;
  let nestedQualified = false;
  let nestedSubjectExpensive = false;
  let nestedAncestorExpensive = false;
  let pseudoName = '';
  let pseudoStart = -1;

  for (let index = 0; index < compound.length; index++) {
    const char = compound[index];
    if (quote) {
      if (char === '\\') index++;
      else if (char === quote) quote = '';
      continue;
    }
    if (char === '"' || char === "'") {
      quote = char;
      continue;
    }
    if (char === '[') {
      if (depthParen === 0 && depthBracket === 0) hasAttr = true;
      depthBracket++;
      continue;
    }
    if (char === ']') {
      depthBracket = Math.max(0, depthBracket - 1);
      continue;
    }
    if (depthBracket > 0) continue;
    if (char === '(') {
      if (depthParen === 0) {
        const match = /:([a-zA-Z-]+)$/.exec(top);
        pseudoName = match ? match[1].toLowerCase() : '';
        pseudoStart = index + 1;
      }
      depthParen++;
      continue;
    }
    if (char === ')') {
      depthParen = Math.max(0, depthParen - 1);
      if (depthParen === 0 && pseudoStart !== -1) {
        const arg = compound.slice(pseudoStart, index).trim();
        if (pseudoName === 'is' || pseudoName === 'where' || pseudoName === 'not') {
          const branches = splitTopLevel(arg, (c) => c === ',');
          if (
            (pseudoName === 'is' || pseudoName === 'where') &&
            branches.length > 0 &&
            branches.every((branch) => branchQualified(branch))
          ) {
            nestedQualified = true;
          }
          for (const branch of branches) {
            const parts = splitTopLevel(branch, (c) => /[\s>+~]/.test(c));
            const subject = parts.at(-1);
            if (parts.slice(0, -1).some((part) => inspectCompound(part).expensive)) {
              nestedAncestorExpensive = true;
            }
            if (subject && inspectCompound(subject).expensive) {
              nestedSubjectExpensive = true;
            }
          }
        }
        pseudoName = '';
        pseudoStart = -1;
      }
      continue;
    }
    if (depthParen === 0) top += char;
  }

  const beforePseudo = top.replace(/:[^\s.#*]+/g, '');
  const hasTypeOrClassOrId = /[a-zA-Z0-9_-]/.test(beforePseudo.replace(/\*/g, ''));
  const qualified = hasAttr || hasTypeOrClassOrId || nestedQualified;
  const universal = beforePseudo.includes('*');
  const structural = STRUCTURAL_INDEX_PSEUDO.test(top);
  return {
    qualified,
    expensive:
      (!qualified && (universal || structural || nestedSubjectExpensive)) ||
      nestedAncestorExpensive,
  };
}

/** Whether a selector branch's subject (rightmost) compound carries a type/class/id/attr qualifier. */
function branchQualified(selector: string): boolean {
  const compounds = splitTopLevel(selector, (char) => /[\s>+~]/.test(char));
  const subject = compounds.at(-1);
  return subject ? inspectCompound(subject).qualified : false;
}

/** Whether any compound selector in `selector` is unqualified universal or structural. */
function selectorHasExpensiveCompound(selector: string): boolean {
  const compounds = splitTopLevel(selector, (char) => /[\s>+~]/.test(char));
  return compounds.some((compound) => inspectCompound(compound).expensive);
}

/** Extracts every `:has(...)` argument in CSS source outside comments and string literals. */
function findExpensiveHasSelectors(css: string): string[] {
  const clean = stripCssComments(css);
  const hits: string[] = [];
  let quote = '';
  for (let index = 0; index < clean.length; index++) {
    const char = clean[index];
    if (quote) {
      if (char === '\\') index++;
      else if (char === quote) quote = '';
      continue;
    }
    if (char === '"' || char === "'") {
      quote = char;
      continue;
    }
    if (char !== ':' || !/^:has\(/i.test(clean.slice(index, index + 5))) continue;
    const open = index + 5;
    let depth = 1;
    let innerQuote = '';
    let close = -1;
    for (let cursor = open; cursor < clean.length; cursor++) {
      const innerChar = clean[cursor];
      if (innerQuote) {
        if (innerChar === '\\') cursor++;
        else if (innerChar === innerQuote) innerQuote = '';
        continue;
      }
      if (innerChar === '"' || innerChar === "'") {
        innerQuote = innerChar;
        continue;
      }
      if (innerChar === '(') depth++;
      else if (innerChar === ')' && --depth === 0) {
        close = cursor;
        break;
      }
    }
    if (close === -1) continue;
    const inner = clean.slice(open, close).trim();
    const selectors = splitTopLevel(inner, (c) => c === ',');
    if (selectors.some((selector) => selectorHasExpensiveCompound(selector))) {
      hits.push(`:has(${inner})`);
    }
    index = close;
  }
  return hits;
}

it('forbids unqualified universal or structural :has() selectors across desktop stylesheets', () => {
  // Verify the structural checker catches the WebKit O(N^2) invalidation class
  // (including nested :is/:where/:not) while ignoring strings/comments and permitting
  // qualified structural selectors and non-structural state checks.
  expect(findExpensiveHasSelectors('.fan:has(> :nth-child(4)) { display: grid; }')).toHaveLength(1);
  expect(findExpensiveHasSelectors('.box:has(> *) { color: red; }')).toHaveLength(1);
  expect(findExpensiveHasSelectors('.list:has(:first-child) { gap: 0; }')).toHaveLength(1);
  expect(
    findExpensiveHasSelectors('.fan:has(> :is(:nth-child(4))) { display: grid; }'),
  ).toHaveLength(1);
  expect(findExpensiveHasSelectors('.fan:has(> :where(*)) { display: grid; }')).toHaveLength(1);
  expect(
    findExpensiveHasSelectors('.fan:has(> :not(:nth-child(4))) { display: grid; }'),
  ).toHaveLength(1);
  expect(
    findExpensiveHasSelectors('.fan:has(> :is(.card, :nth-child(4))) { display: grid; }'),
  ).toHaveLength(1);
  expect(
    findExpensiveHasSelectors('.fan:has(> .card:is(:first-child > .sub)) { display: grid; }'),
  ).toHaveLength(1);
  expect(findExpensiveHasSelectors('.fan:has(> *, > :first-child) { gap: 0; }')).toHaveLength(1);
  expect(
    findExpensiveHasSelectors('.a { content: "/*"; } .fan:has(> :nth-child(4)) { display: grid; }'),
  ).toHaveLength(1);
  expect(findExpensiveHasSelectors('.a { content: ":has(> *)"; }')).toEqual([]);
  expect(findExpensiveHasSelectors('.a:has(.foo/*note*/:nth-child(4)) { gap: 0; }')).toEqual([]);
  expect(findExpensiveHasSelectors('.list:has(> .card:not(:first-child)) { gap: 0; }')).toEqual([]);
  expect(
    findExpensiveHasSelectors('.list:has(> .card:is(:first-child, :last-child)) { gap: 0; }'),
  ).toEqual([]);
  expect(
    findExpensiveHasSelectors('.fan:has(> :is(.card, .promo):nth-child(4)) { display: grid; }'),
  ).toEqual([]);
  expect(
    findExpensiveHasSelectors(
      'ul:not(:has(> .palette-group:nth-child(4 of .palette-group))) { gap: 0; }',
    ),
  ).toEqual([]);
  expect(findExpensiveHasSelectors('.tab:not(:has(> :focus-visible)) { display: none; }')).toEqual(
    [],
  );

  const desktopRoot = resolve(import.meta.dirname, '..');
  const files = globSync(resolve(desktopRoot, 'src/**/*.css')).sort();
  expect(files.length).toBeGreaterThan(0);
  const violations: string[] = [];
  for (const file of files) {
    const css = readFileSync(file, 'utf8');
    const rel = relative(desktopRoot, file);
    for (const hit of findExpensiveHasSelectors(css)) violations.push(`${rel}: ${hit}`);
  }
  expect(violations).toEqual([]);
});
