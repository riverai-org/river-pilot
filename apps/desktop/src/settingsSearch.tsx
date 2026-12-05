import {
  createContext,
  use,
  useLayoutEffect,
  useState,
  type ComponentProps,
  type ReactNode,
  type RefObject,
} from 'react';

/**
 * Settings search reads what Settings shows: each page, each group's heading,
 * and each setting's text, its menu choices, and the config keys and
 * shortcuts its controls name in `data-search`. A setting is any element in
 * a group and the paragraphs after it, which describe it, and any element
 * marked `data-setting-part`, such as a field a choice reveals; paragraphs
 * before any other element are a note of their own. A group inside a group (such
 * as an individual provider's details) is searched as its own group, and so is one
 * inside any element of a group; an element marked `data-group-heading` (a
 * list row's own line) stands for its group's heading, shown with whatever
 * in the group matches. Settings that do not match are hidden in
 * place, so every result is the live control; an error paragraph
 * (`role="alert"`) shows whenever its group or container does.
 *
 * Keep a label's text in an element of its own (`<span>`): WebKit paints no
 * highlight on text that sits directly in a label beside a block-level or
 * grid-placed control.
 */

/** Marks an element search hides. Kept apart from `hidden`, which React may own. */
const HIDDEN = 'data-search-hidden';
const MARKS = 'settings-search';
/** WebKit repaints every registered range on every frame, so a short query marks only the first ones. */
const MARK_LIMIT = 300;

export interface SearchResults {
  /** Settings shown. */
  total: number;
  /** Settings shown on each page, by page id. */
  pages: Readonly<Record<string, number>>;
}

export const NO_RESULTS: SearchResults = { total: 0, pages: {} };

/** Lowercase, without accents, so "resume" finds "Résumé". */
export function fold(text: string): string {
  return text.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();
}

/** The words a setting must all contain, in any order. */
export function searchTerms(query: string): string[] {
  return [...new Set(fold(query).split(/\s+/).filter(Boolean))];
}

interface Page {
  id: string;
  label: string;
  searching: boolean;
  /** Ends the search and shows the group titled `group` (or the page's first untitled one). */
  reveal(page: string, group: string | undefined): void;
}

const PageContext = createContext<Page | null>(null);

export function SettingsPage({ children, ...page }: Page & { children: ReactNode }) {
  return (
    <PageContext value={page}>
      <section className="settings-page" data-page={page.id} data-label={page.label}>
        {children}
      </section>
    </PageContext>
  );
}

/** Whether Settings is searching: a setting that folds away shows while it does. */
export function useSettingsSearching(): boolean {
  return use(PageContext)?.searching ?? false;
}

/**
 * What few need, folded under a line that opens it ("Learn more", "Daily
 * limits"). It is part of the setting before it, and it is open while
 * Settings searches, so what it holds is found where it is.
 */
export function SettingsMore({
  summary = 'Learn more',
  settings = false,
  children,
}: {
  summary?: string;
  /**
   * It holds settings of its own ("Daily limits"), each searched as one,
   * rather than more about the setting before it.
   */
  settings?: boolean;
  children: ReactNode;
}) {
  const searching = useSettingsSearching();
  return (
    <details
      className="settings-more"
      data-setting-part={settings ? undefined : ''}
      data-settings-fold={settings ? '' : undefined}
      open={searching || undefined}
    >
      <summary>{summary}</summary>
      {children}
    </details>
  );
}

/** Whether a group is inside another, whose heading names the page. */
const NestedContext = createContext(false);

/**
 * A heading and its settings. While searching, a page's own group's heading
 * names the page and opens the group there; a group inside one keeps a plain
 * subheading.
 */
export function SettingsGroup({
  title,
  untitled = false,
  className,
  children,
  ...section
}: {
  title?: string;
  /** A group inside a group that shows its title in its own way, such as a list row: no heading. */
  untitled?: boolean;
} & ComponentProps<'section'>) {
  const page = use(PageContext);
  const nested = use(NestedContext);
  return (
    <section
      {...section}
      className={className ? `settings-group ${className}` : 'settings-group'}
      data-group={title ?? ''}
    >
      {nested ? (
        title && !untitled && <h4 className="settings-heading">{title}</h4>
      ) : page?.searching ? (
        <h3 className="settings-heading">
          <button
            type="button"
            title={`Show in ${page.label}`}
            onClick={() => {
              page.reveal(page.id, title);
            }}
          >
            <span className="settings-crumb">{page.label}</span>
            {title && (
              <>
                <span className="settings-crumb-separator" aria-hidden="true">
                  ›
                </span>
                {title}
              </>
            )}
          </button>
        </h3>
      ) : (
        title && <h3 className="settings-heading">{title}</h3>
      )}
      <NestedContext value={true}>{children}</NestedContext>
    </section>
  );
}

function searchText(elements: Element[]): string {
  return elements
    .flatMap((element) => [
      element.textContent ?? '',
      ...[element, ...element.querySelectorAll('[data-search]')].map(
        (named) => named.getAttribute('data-search') ?? '',
      ),
    ])
    .join('\n');
}

interface Search {
  terms: string[];
  /** What shows, for marking. */
  shown: Element[];
  memory: SearchMemory;
}

/**
 * What earlier passes of one query showed. A setting the user works in may
 * change its text (Replace turning into a key field), which must not take
 * it out of the results: what one query showed stays shown, and so do the
 * setting that holds the focus and an element that replaces a shown one.
 */
export interface SearchMemory {
  kept: WeakSet<Element>;
}

export function searchMemory(): SearchMemory {
  return { kept: new WeakSet() };
}

/**
 * Passes a shown element's place in the results to what replaces it in the
 * same change, such as a saved key's row giving way to its editor.
 */
export function inheritResults(records: MutationRecord[], memory: SearchMemory) {
  const replaced = new Set<Node>();
  for (const record of records)
    for (const node of record.removedNodes)
      if (node instanceof Element && memory.kept.has(node)) replaced.add(record.target);
  for (const record of records)
    if (replaced.has(record.target))
      for (const node of record.addedNodes) if (node instanceof Element) memory.kept.add(node);
}

/** Shows the settings among `element`'s children that match, with `context`, the names around them; returns how many. */
function searchIn(element: Element, context: string, search: Search): number {
  const { memory } = search;
  let found = 0;
  let setting: Element[] = [];
  const settle = () => {
    if (setting.length === 0) return;
    const text = `${context}\n${fold(searchText(setting))}`;
    const focus = element.ownerDocument.activeElement;
    if (
      setting.some((part) => memory.kept.has(part) || part.contains(focus)) ||
      search.terms.every((term) => text.includes(term))
    ) {
      found += 1;
      search.shown.push(...setting);
      for (const part of setting) memory.kept.add(part);
    } else
      for (const part of setting) {
        // An error stays in sight while anything around it shows: it may be
        // the only answer to a form that matched.
        if (part.getAttribute('role') !== 'alert') part.setAttribute(HIDDEN, '');
      }
    setting = [];
  };
  for (const child of element.children) {
    // A disclosure's summary stays: it is how its settings show.
    if (
      child.classList.contains('settings-heading') ||
      child.hasAttribute('data-group-heading') ||
      child.tagName === 'SUMMARY'
    )
      continue;
    if (child.hasAttribute('data-settings-fold')) {
      // Settings folded away are searched one by one, under the name of their fold.
      settle();
      const summary = child.querySelector(':scope > summary')?.textContent ?? '';
      const inside = searchIn(child, `${context}\n${fold(summary)}`, search);
      if (inside === 0) child.setAttribute(HIDDEN, '');
      found += inside;
    } else if (child.classList.contains('settings-group')) {
      settle();
      found += searchGroup(child as HTMLElement, context, search);
    } else if (child.querySelector('.settings-group')) {
      settle();
      const inside = searchIn(child, context, search);
      if (inside === 0) child.setAttribute(HIDDEN, '');
      found += inside;
    } else if (
      (child.tagName === 'P' || child.hasAttribute('data-setting-part')) &&
      setting.length > 0
    )
      setting.push(child);
    else {
      settle();
      setting = [child];
    }
  }
  settle();
  return found;
}

function searchGroup(group: HTMLElement, context: string, search: Search): number {
  // A group may be known by another name too (`data-search-also`): Serper is web search.
  const names = `${group.dataset.group ?? ''} ${group.dataset.searchAlso ?? ''}`;
  const found = searchIn(group, `${context}\n${fold(names)}`, search);
  if (found === 0) group.setAttribute(HIDDEN, '');
  else
    search.shown.push(
      ...group.querySelectorAll(':scope > .settings-heading, :scope > [data-group-heading]'),
    );
  return found;
}

/**
 * Shows the settings under `body` that contain every word of `query`, here
 * or in the names of their page and groups, hides the rest, and returns the
 * counts and the ranges of text to mark. An empty query shows everything.
 * `memory` carries one query's earlier passes over the same settings.
 */
export function applySearch(
  body: Element,
  query: string,
  memory = searchMemory(),
): { results: SearchResults; marks: Range[] } {
  for (const element of body.querySelectorAll(`[${HIDDEN}]`)) element.removeAttribute(HIDDEN);
  const terms = searchTerms(query);
  if (terms.length === 0) return { results: NO_RESULTS, marks: [] };
  const search: Search = { terms, shown: [], memory };
  const pages: Record<string, number> = {};
  let total = 0;
  for (const page of body.querySelectorAll<HTMLElement>('.settings-page')) {
    const count = searchIn(page, fold(page.dataset.label ?? ''), search);
    if (count === 0) page.setAttribute(HIDDEN, '');
    pages[page.dataset.page ?? ''] = count;
    total += count;
  }
  return { results: { total, pages }, marks: marks(search.shown, terms) };
}

/** `text` folded, with where in `text` each folded character came from. */
function foldedWithSource(text: string) {
  let folded = '';
  const starts: number[] = [];
  const ends: number[] = [];
  let index = 0;
  for (const char of text) {
    const piece = fold(char);
    for (let i = 0; i < piece.length; i += 1) {
      starts.push(index);
      ends.push(index + char.length);
    }
    folded += piece;
    index += char.length;
  }
  return { folded, starts, ends };
}

function marks(elements: Element[], terms: string[]): Range[] {
  const ranges: Range[] = [];
  for (const element of elements) {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT, {
      // A menu's choices and a field's text do not take marks.
      acceptNode: (node) =>
        node.parentElement?.closest('select, textarea')
          ? NodeFilter.FILTER_REJECT
          : NodeFilter.FILTER_ACCEPT,
    });
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const { folded, starts, ends } = foldedWithSource(node.nodeValue ?? '');
      for (const term of terms) {
        for (let at = folded.indexOf(term); at !== -1; at = folded.indexOf(term, at + 1)) {
          const range = document.createRange();
          range.setStart(node, starts[at]);
          range.setEnd(node, ends[at + term.length - 1]);
          ranges.push(range);
          if (ranges.length === MARK_LIMIT) return ranges;
        }
      }
    }
  }
  return ranges;
}

function mark(ranges: Range[]) {
  if (typeof Highlight === 'undefined' || !CSS.highlights) return;
  if (ranges.length === 0) CSS.highlights.delete(MARKS);
  else CSS.highlights.set(MARKS, new Highlight(...ranges));
}

function same(a: SearchResults, b: SearchResults) {
  const pages = Object.keys(a.pages);
  return (
    a.total === b.total &&
    pages.length === Object.keys(b.pages).length &&
    pages.every((page) => a.pages[page] === b.pages[page])
  );
}

/**
 * Applies `query` to the settings under `body`, again whenever their text
 * changes (a model list that loads, a shortcut recorded), and marks the
 * matches. Until the query changes, what it showed stays shown.
 */
export function useSettingsSearch(
  body: RefObject<HTMLElement | null>,
  query: string,
): SearchResults {
  const [results, setResults] = useState(NO_RESULTS);
  useLayoutEffect(() => {
    const element = body.current;
    if (!element) return;
    const memory = searchMemory();
    const run = () => {
      const next = applySearch(element, query, memory);
      mark(next.marks);
      setResults((current) => (same(current, next.results) ? current : next.results));
    };
    run();
    if (searchTerms(query).length === 0) return;
    const observer = new MutationObserver((records) => {
      inheritResults(records, memory);
      run();
    });
    observer.observe(element, {
      childList: true,
      subtree: true,
      characterData: true,
      attributeFilter: ['data-search'],
    });
    return () => {
      observer.disconnect();
      mark([]);
    };
  }, [body, query]);
  return results;
}

/** The first control search shows, which the down arrow or Enter in the search box moves to. */
export function firstResult(body: Element): HTMLElement | undefined {
  return [
    ...body.querySelectorAll<HTMLElement>(
      '.settings-page :is(input, select, textarea, button, [tabindex]:not([tabindex="-1"]))',
    ),
  ].find(
    (control) =>
      !control.closest(`.settings-heading, [${HIDDEN}]`) && !control.matches(':disabled'),
  );
}
