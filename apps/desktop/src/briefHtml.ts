/**
 * Detection, platform capability checks, Markdown fallback extraction, and
 * theme-aware preparation of self-contained Rich HTML briefs. HTML briefs are
 * classified strictly from their content so rendering never depends on whether
 * the authoring setting is currently toggled on.
 */

import type { Artifact } from './types';

export type BriefTheme = 'light' | 'dark';

/**
 * Daemon capability (`link::RICH_HTML_BRIEFS`) advertising that `create_brief`,
 * `update_brief`, and `update_note` persist HTML briefs in `html` alongside a
 * readable Markdown fallback in `text`.
 */
export const RICH_HTML_BRIEFS_CAPABILITY = 'rich_html_briefs';

/**
 * Strict Content-Security-Policy applied to rendered interactive HTML briefs
 * (paired with the HTTP response header in `page_preview.rs`). Allows inline
 * scripts and styles inside the opaque-origin sandbox while blocking all
 * external network fetches, external scripts, workspace images, forms,
 * `<base>`, and nested frames.
 */
export const BRIEF_HTML_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; form-action 'none'; base-uri 'none'; frame-src 'none';";

/**
 * Top-level HTML block elements accepted immediately after a leading `<style>`
 * block when classifying a fragment-style self-contained HTML brief.
 */
const HTML_ROOT_AFTER_STYLE = new Set([
  'main',
  'article',
  'section',
  'div',
  'header',
  'body',
  'svg',
  'figure',
  'table',
  'h1',
]);

function isAsciiWhitespace(ch: string | undefined): boolean {
  return ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === '\f';
}

function skipLeadingWsAndComments(input: string): string {
  let s = input;
  while (true) {
    s = s.trimStart();
    if (s.startsWith('<!--')) {
      const end = s.indexOf('-->', 4);
      if (end === -1) return s;
      s = s.slice(end + 3);
    } else {
      return s;
    }
  }
}

function stripOpenTag(s: string, tag: string): string | null {
  if (!s.startsWith('<')) return null;
  if (s.slice(1, 1 + tag.length).toLowerCase() !== tag) return null;
  const next = s[1 + tag.length];
  if (next !== '>' && !isAsciiWhitespace(next)) return null;
  const end = s.indexOf('>', 1 + tag.length);
  if (end === -1) return null;
  return s.slice(end + 1);
}

function startsWithDoctypeHtml(s: string): boolean {
  if (!s.slice(0, 9).toLowerCase().startsWith('<!doctype')) return false;
  if (!isAsciiWhitespace(s[9])) return false;
  let i = 10;
  while (i < s.length && isAsciiWhitespace(s[i])) i += 1;
  if (s.slice(i, i + 4).toLowerCase() !== 'html') return false;
  const next = s[i + 4];
  if (next !== '>' && !isAsciiWhitespace(next)) return false;
  return s.indexOf('>', i + 4) !== -1;
}

function skipUntilCloseTag(s: string, tag: string): string | null {
  const re = new RegExp(`</${tag}[ \\t\\n\\r\\f]*>`, 'i');
  const match = re.exec(s);
  if (!match) return null;
  return s.slice(match.index + match[0].length);
}

/**
 * Returns `true` when `text` is a self-contained HTML document (starting, after
 * optional UTF-8 BOM, whitespace, and HTML comments, with `<!DOCTYPE html>`,
 * `<html...>`, `<head...>`, `<body...>`, or `<style>...</style>` followed
 * directly by a top-level HTML container tag).
 *
 * Markdown briefs that merely contain inline HTML tags (`<details>`, `<div>`,
 * `<table>`, `<img>`) or fenced ```` ```html ```` blocks return `false`.
 */
export function isHtmlBrief(text: string): boolean {
  const withoutBom = text.startsWith('\uFEFF') ? text.slice(1) : text;
  const rest = skipLeadingWsAndComments(withoutBom);
  if (
    startsWithDoctypeHtml(rest) ||
    stripOpenTag(rest, 'html') !== null ||
    stripOpenTag(rest, 'head') !== null ||
    stripOpenTag(rest, 'body') !== null
  ) {
    return true;
  }
  const afterStyleOpen = stripOpenTag(rest, 'style');
  if (afterStyleOpen !== null) {
    const afterStyle = skipUntilCloseTag(afterStyleOpen, 'style');
    if (afterStyle !== null) {
      const next = skipLeadingWsAndComments(afterStyle);
      for (const tag of HTML_ROOT_AFTER_STYLE) {
        if (stripOpenTag(next, tag) !== null) return true;
      }
    }
  }
  return false;
}

/**
 * Returns the HTML source for a brief artifact when it is a Rich HTML brief:
 * prefers the dedicated `artifact.html` field (paired with a Markdown fallback
 * in `artifact.text`) and falls back to detecting raw HTML directly in
 * `artifact.text` (for briefs received from older daemons or external writers).
 */
export function briefHtmlSource(
  artifact?: Pick<Artifact, 'kind' | 'text' | 'html'>,
): string | undefined {
  if (!artifact || artifact.kind !== 'brief') return undefined;
  if (artifact.html && artifact.html.trim().length > 0) return artifact.html;
  return isHtmlBrief(artifact.text) ? artifact.text : undefined;
}

/**
 * Whether this desktop platform has the native isolated-world HTML preview
 * bridge (`page_preview.rs`: macOS WKWebView and Linux WebKitGTK). On Windows
 * WebView2 the isolated link/selection bridge is not installed, so HTML briefs
 * render their Markdown fallback to keep citations and selection quoting live
 * while still allowing raw HTML inspection in Source mode.
 */
export function supportsRichHtmlPreview(): boolean {
  return !(globalThis.navigator?.platform ?? '').toLowerCase().includes('win');
}

/**
 * Returns a Markdown representation of a brief for platforms without the
 * isolated preview bridge (Windows). Uses the persisted Markdown fallback in
 * `artifact.text` when present, or extracts readable Markdown with clickable
 * citations from raw HTML via `DOMParser` when a peer sent HTML-only `text`.
 */
export function briefMarkdownFallback(
  artifact: Pick<Artifact, 'title' | 'summary' | 'text' | 'html'>,
  overrideHtml?: string,
): string {
  if (overrideHtml === undefined && artifact.html && !isHtmlBrief(artifact.text)) {
    return artifact.text;
  }
  const html = overrideHtml ?? artifact.html ?? artifact.text;
  return htmlToMarkdownFallback(html, artifact.title, artifact.summary);
}

const SEARCH_BLOCK_TAGS = new Set([
  'address',
  'article',
  'aside',
  'blockquote',
  'br',
  'caption',
  'dd',
  'details',
  'div',
  'dl',
  'dt',
  'figcaption',
  'figure',
  'footer',
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'header',
  'hr',
  'li',
  'main',
  'nav',
  'ol',
  'p',
  'pre',
  'section',
  'summary',
  'table',
  'tbody',
  'td',
  'text',
  'tfoot',
  'th',
  'thead',
  'title',
  'tr',
  'ul',
]);

const searchBodyCache = new WeakMap<Artifact, string>();

/**
 * Extracts visible plain text from a brief artifact for full-text list search.
 * For HTML briefs, strips `<head>`, `<style>`, `<script>`, `<noscript>`,
 * `<template>`, `<defs>`, and HTML markup so CSS custom properties and tags
 * never produce false-positive matches.
 */
export function briefSearchableBody(artifact: Pick<Artifact, 'text' | 'html'>): string {
  const html =
    typeof artifact.html === 'string' && artifact.html.trim().length > 0
      ? artifact.html
      : typeof artifact.text === 'string' && isHtmlBrief(artifact.text)
        ? artifact.text
        : undefined;
  if (!html) {
    return typeof artifact.text === 'string' ? artifact.text.replace(/\s+/g, ' ').trim() : '';
  }
  const doc = new DOMParser().parseFromString(html, 'text/html');
  for (const el of [...doc.querySelectorAll('[data-rp-questions]')]) {
    renderQuestionsFallbackElement(doc, el);
  }
  for (const node of [...doc.querySelectorAll('head, style, script, noscript, template, defs')]) {
    node.remove();
  }
  const parts: string[] = [];
  const walk = (node: Node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      if (node.textContent) parts.push(node.textContent);
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node as Element;
    const tag = el.localName.toLowerCase();
    const block = SEARCH_BLOCK_TAGS.has(tag);
    if (block) parts.push(' ');
    for (const child of el.childNodes) walk(child);
    if (block) parts.push(' ');
  };
  if (doc.body) walk(doc.body);
  return parts.join('').replace(/\s+/g, ' ').trim();
}

/** Memoized `briefSearchableBody` keyed by `Artifact` object identity. */
export function cachedBriefSearchBody(artifact: Artifact): string {
  const hit = searchBodyCache.get(artifact);
  if (hit !== undefined) return hit;
  const text = briefSearchableBody(artifact);
  searchBodyCache.set(artifact, text);
  return text;
}

function isSafeMarkdownHref(href: string): boolean {
  const trimmed = href.trim();
  if (!trimmed || trimmed.startsWith('#')) return false;
  return !isDangerousUrl(trimmed) && !trimmed.toLowerCase().startsWith('data:');
}

const RP_QUESTIONS_BLOCK_TAGS = new Set([
  'p',
  'div',
  'section',
  'article',
  'aside',
  'header',
  'footer',
  'main',
  'nav',
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'ul',
  'ol',
  'li',
  'dl',
  'dt',
  'dd',
  'table',
  'tr',
  'td',
  'th',
  'blockquote',
  'pre',
  'br',
  'hr',
  'details',
  'summary',
]);

function renderQuestionsFallbackElement(doc: Document, container: Element): void {
  const jsonNode = container.querySelector('script[type="application/json"]');
  if (!jsonNode?.textContent) return;
  // Inspect existing non-script static text and `<li>` offsets inside the
  // container so option deduplication is scoped to each question's own static
  // span and incomplete questions emit a complete labeled block instead of
  // attaching choices under a different heading.
  const clone = container.cloneNode(true) as Element;
  for (const script of [...clone.querySelectorAll('script')]) script.remove();
  let existingText = '';
  let pendingSpace = false;
  const staticListItems: Array<{ pos: number; text: string }> = [];
  const appendRaw = (raw: string): void => {
    for (const ch of raw) {
      if (/\s/.test(ch)) {
        if (existingText.length > 0) pendingSpace = true;
      } else {
        if (pendingSpace) {
          existingText += ' ';
          pendingSpace = false;
        }
        existingText += ch;
      }
    }
  };
  const collectStatic = (node: Node): void => {
    if (node.nodeType === Node.TEXT_NODE) {
      appendRaw(node.textContent ?? '');
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node as Element;
    const tag = el.localName.toLowerCase();
    const isBlock = RP_QUESTIONS_BLOCK_TAGS.has(tag);
    if (isBlock && existingText.length > 0) pendingSpace = true;
    const isLi = tag === 'li';
    const liStart = existingText.length;
    for (const child of el.childNodes) collectStatic(child);
    if (isLi) {
      const liText = (el.textContent ?? '').replace(/\s+/g, ' ').trim();
      if (liText) staticListItems.push({ pos: liStart, text: liText });
    }
    if (isBlock && existingText.length > 0) pendingSpace = true;
  };
  collectStatic(clone);

  const optionAlreadyListed = (items: string[], opt: string): boolean => {
    const norm = opt.replace(/\s+/g, ' ').trim();
    return items.some(
      (item) => item === norm || item.startsWith(`${norm} (`) || item.startsWith(`${norm} —`),
    );
  };
  try {
    const parsed: unknown = JSON.parse(jsonNode.textContent);
    const list = Array.isArray(parsed)
      ? parsed
      : parsed &&
          typeof parsed === 'object' &&
          Array.isArray((parsed as { questions?: unknown }).questions)
        ? (parsed as { questions: unknown[] }).questions
        : [];
    if (!list.length) return;

    type ParsedQ = {
      prompt: string;
      normalizedPrompt: string;
      options: string[];
      matchedSpan: [number, number] | null;
    };
    const parsedQuestions: ParsedQ[] = [];
    for (const item of list) {
      if (!item || typeof item !== 'object') continue;
      const q = (item as { question?: unknown }).question;
      if (typeof q !== 'string' || !q.trim()) continue;
      const opts = Array.isArray((item as { options?: unknown }).options)
        ? (item as { options: unknown[] }).options
            .filter((o): o is string => typeof o === 'string' && o.trim().length > 0)
            .map((o) => o.trim())
        : [];
      parsedQuestions.push({
        prompt: q.trim(),
        normalizedPrompt: q.replace(/\s+/g, ' ').trim(),
        options: opts,
        matchedSpan: null,
      });
    }
    if (!parsedQuestions.length) return;

    const usedOffsets = new Map<string, number>();
    for (const q of parsedQuestions) {
      if (!existingText) continue;
      const searchFrom = usedOffsets.get(q.normalizedPrompt) ?? 0;
      const idx = existingText.indexOf(q.normalizedPrompt, searchFrom);
      if (idx !== -1) {
        const end = idx + q.normalizedPrompt.length;
        q.matchedSpan = [idx, end];
        usedOffsets.set(q.normalizedPrompt, end);
      }
    }

    const matchedStarts = parsedQuestions
      .map((q, idx) => (q.matchedSpan ? { idx, start: q.matchedSpan[0] } : null))
      .filter((entry): entry is { idx: number; start: number } => entry !== null);

    const frag = doc.createDocumentFragment();
    let appendedAny = false;
    for (let idx = 0; idx < parsedQuestions.length; idx += 1) {
      const q = parsedQuestions[idx]!;
      let promptPresent = false;
      let missingOpts = q.options;
      let canAttachDirectly = false;
      if (q.matchedSpan) {
        promptPresent = true;
        const end = q.matchedSpan[1];
        let nextPromptStart = existingText.length;
        for (const other of matchedStarts) {
          if (other.idx !== idx && other.start >= end && other.start < nextPromptStart) {
            nextPromptStart = other.start;
          }
        }
        const ownItems = staticListItems
          .filter((entry) => entry.pos >= end && entry.pos < nextPromptStart)
          .map((entry) => entry.text);
        missingOpts = q.options.filter((opt) => !optionAlreadyListed(ownItems, opt));
        const trailing = existingText.slice(end).trim();
        const onlyOwnListFollows = trailing === ownItems.join(' ');
        canAttachDirectly =
          !appendedAny && nextPromptStart === existingText.length && onlyOwnListFollows;
      }
      if (promptPresent && missingOpts.length === 0) continue;
      const optsToEmit = canAttachDirectly ? missingOpts : q.options;
      if (!canAttachDirectly) {
        const p = doc.createElement('p');
        const strong = doc.createElement('strong');
        strong.textContent = q.prompt;
        p.append(strong);
        frag.append(p);
      }
      if (optsToEmit.length) {
        const ul = doc.createElement('ul');
        for (const opt of optsToEmit) {
          const li = doc.createElement('li');
          li.textContent = opt;
          ul.append(li);
        }
        frag.append(ul);
      }
      appendedAny = true;
    }
    jsonNode.remove();
    if (frag.childNodes.length) container.append(frag);
  } catch {
    // Ignore malformed JSON blocks in fallback extraction.
  }
}

function htmlToMarkdownFallback(rawHtml: string, title: string, summary: string): string {
  const doc = new DOMParser().parseFromString(rawHtml, 'text/html');
  for (const el of [...doc.querySelectorAll('[data-rp-questions]')]) {
    renderQuestionsFallbackElement(doc, el);
  }
  for (const node of [...doc.querySelectorAll('head, style, script, noscript, template, defs')]) {
    node.remove();
  }
  const parts: string[] = [];
  const walk = (node: Node): string => {
    if (node.nodeType === Node.TEXT_NODE) {
      return (node.textContent ?? '').replace(/\s+/g, ' ');
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return '';
    const el = node as Element;
    const tag = el.localName.toLowerCase();
    const children = () => [...el.childNodes].map(walk).join('');
    switch (tag) {
      case 'h1':
      case 'h2':
      case 'h3':
      case 'h4':
      case 'h5':
      case 'h6': {
        const level = Number(tag[1]);
        const text = children().trim();
        return text ? `\n\n${'#'.repeat(level)} ${text}\n\n` : '';
      }
      case 'a': {
        const label = children().trim();
        if (!label) return '';
        const href = (el.getAttribute('href') ?? '').trim();
        if (!isSafeMarkdownHref(href)) return label;
        const safeLabel = label.replace(/\[/g, '\\[').replace(/\]/g, '\\]');
        const safeHref = href
          .replace(/\s+/g, '%20')
          .replace(/\(/g, '%28')
          .replace(/\)/g, '%29')
          .replace(/</g, '%3C')
          .replace(/>/g, '%3E');
        return `[${safeLabel}](${safeHref})`;
      }
      case 'summary': {
        const text = children().trim();
        return text ? `\n\n**${text}**\n\n` : '';
      }
      case 'li': {
        const text = children().trim();
        return text ? `\n- ${text}` : '';
      }
      case 'br':
        return '\n';
      case 'hr':
        return '\n\n---\n\n';
      case 'pre': {
        const text = (el.textContent ?? '').replace(/^[\r\n]+|[\r\n]+$/g, '');
        if (!text) return '';
        let maxRun = 0;
        let run = 0;
        for (let idx = 0; idx < text.length; idx += 1) {
          if (text[idx] === '`') {
            run += 1;
            if (run > maxRun) maxRun = run;
          } else {
            run = 0;
          }
        }
        const fence = '`'.repeat(Math.max(3, maxRun + 1));
        return `\n\n${fence}\n${text}\n${fence}\n\n`;
      }
      case 'code': {
        const text = (el.textContent ?? '').trim();
        return text ? `\`${text}\`` : '';
      }
      case 'table': {
        const MAX_TABLE_COLS = 64;
        const MAX_TABLE_GRID_CELLS = 20_000;
        const rows = [...el.querySelectorAll('tr')].filter((row) => row.closest('table') === el);
        if (rows.length === 0) return '';
        type Cell = { text: string; colspan: number; rowspan: number };
        type Row = { group: Element | null; cells: Cell[] };
        const parsedRows: Row[] = [];
        for (const row of rows) {
          const cells: Cell[] = [];
          for (const cell of row.querySelectorAll('th, td')) {
            if (cell.closest('tr') !== row) continue;
            const rawCol = Number.parseInt(cell.getAttribute('colspan') ?? '1', 10);
            const rawRow = Number.parseInt(cell.getAttribute('rowspan') ?? '1', 10);
            // HTML5 `rowspan="0"` spans the remaining rows of the current row group.
            const rowspan = !Number.isFinite(rawRow)
              ? 1
              : rawRow === 0
                ? 0
                : Math.min(65_534, Math.max(1, rawRow));
            cells.push({
              text: walk(cell).replace(/\s+/g, ' ').trim().replace(/\|/g, '\\|'),
              colspan: Number.isFinite(rawCol) ? Math.min(MAX_TABLE_COLS, Math.max(1, rawCol)) : 1,
              rowspan,
            });
          }
          parsedRows.push({ group: row.parentElement, cells });
        }
        if (!parsedRows.some((row) => row.cells.length > 0)) return '';

        const spanFor = (rowspan: number) => (rowspan === 0 ? Infinity : rowspan - 1);
        const consume = (spans: number[], idx: number) => {
          if (spans[idx] > 0 && Number.isFinite(spans[idx])) spans[idx] -= 1;
        };

        // Measure logical column width (honoring colspan, rowspan, rowspan="0",
        // and row-group boundaries) before allocating an expanded GFM grid so
        // adversarial tables stay bounded.
        const measureSpans: number[] = [];
        let prevGroup: Element | null | undefined;
        let maxCols = 0;
        let withinBudget = true;
        for (const row of parsedRows) {
          if (prevGroup !== row.group) {
            measureSpans.length = 0;
            prevGroup = row.group;
          }
          let col = 0;
          for (const cell of row.cells) {
            while (col < measureSpans.length && measureSpans[col] > 0) {
              consume(measureSpans, col);
              col += 1;
            }
            const end = col + cell.colspan;
            if (end > MAX_TABLE_COLS) {
              withinBudget = false;
              break;
            }
            while (measureSpans.length < end) measureSpans.push(0);
            const nextSpan = spanFor(cell.rowspan);
            for (let k = col; k < end; k += 1) {
              measureSpans[k] = Math.max(measureSpans[k], nextSpan);
            }
            col = end;
          }
          if (!withinBudget) break;
          while (col < measureSpans.length) {
            consume(measureSpans, col);
            col += 1;
          }
          maxCols = Math.max(maxCols, measureSpans.length);
          if (parsedRows.length * maxCols > MAX_TABLE_GRID_CELLS) {
            withinBudget = false;
            break;
          }
        }

        if (!withinBudget || maxCols === 0) {
          const fallbackLines: string[] = [];
          for (const row of parsedRows) {
            const values = row.cells.map((c) => c.text).filter(Boolean);
            if (values.length > 0) fallbackLines.push(`- ${values.join(' · ')}`);
          }
          return fallbackLines.length > 0 ? `\n\n${fallbackLines.join('\n')}\n\n` : '';
        }

        const activeSpans = Array.from({ length: maxCols }, () => 0);
        let activeGroup: Element | null | undefined;
        let headerEmitted = false;
        const lines: string[] = [];
        for (const row of parsedRows) {
          if (activeGroup !== row.group) {
            activeSpans.fill(0);
            activeGroup = row.group;
          }
          const gridRow = Array.from({ length: maxCols }, () => '');
          let col = 0;
          for (const cell of row.cells) {
            while (col < maxCols && activeSpans[col] > 0) {
              consume(activeSpans, col);
              col += 1;
            }
            if (col >= maxCols) break;
            gridRow[col] = cell.text;
            const end = Math.min(maxCols, col + cell.colspan);
            const nextSpan = spanFor(cell.rowspan);
            for (let k = col; k < end; k += 1) {
              activeSpans[k] = Math.max(activeSpans[k], nextSpan);
            }
            col = end;
          }
          while (col < maxCols) {
            consume(activeSpans, col);
            col += 1;
          }
          if (row.cells.length === 0) continue;
          lines.push(`| ${gridRow.join(' | ')} |`);
          if (!headerEmitted) {
            lines.push(`| ${Array.from({ length: maxCols }, () => '---').join(' | ')} |`);
            headerEmitted = true;
          }
        }
        return `\n\n${lines.join('\n')}\n\n`;
      }
      case 'svg': {
        const labels = [...el.querySelectorAll('title, text')]
          .map((item) => (item.textContent ?? '').trim())
          .filter(Boolean);
        return labels.length > 0 ? `\n\n${labels.join(' · ')}\n\n` : '';
      }
      case 'p':
      case 'div':
      case 'section':
      case 'article':
      case 'main':
      case 'header':
      case 'footer':
      case 'details':
      case 'ul':
      case 'ol':
      case 'blockquote':
        return `\n\n${children().trim()}\n\n`;
      default:
        return children();
    }
  };
  parts.push(walk(doc.body));
  let fenceLen: number | null = null;
  let blankRun = 0;
  const normalizedLines: string[] = [];
  for (const rawLine of parts.join('').split('\n')) {
    const trimmed = rawLine.trim();
    const isPureFence = trimmed.length >= 3 && /^`+$/.test(trimmed);
    if (fenceLen === null && isPureFence) {
      fenceLen = trimmed.length;
      blankRun = 0;
      normalizedLines.push(trimmed);
      continue;
    }
    if (fenceLen !== null && isPureFence && trimmed.length >= fenceLen) {
      fenceLen = null;
      blankRun = 0;
      normalizedLines.push(trimmed);
      continue;
    }
    if (fenceLen !== null) {
      normalizedLines.push(rawLine.replace(/\r$/, ''));
      continue;
    }
    if (!trimmed) {
      blankRun += 1;
      if (blankRun <= 1 && normalizedLines.length > 0) normalizedLines.push('');
    } else {
      blankRun = 0;
      normalizedLines.push(trimmed);
    }
  }
  const cleaned = normalizedLines.join('\n').trim();
  if (cleaned) return cleaned;
  return [title.trim() ? `# ${title.trim()}` : '', summary.trim()].filter(Boolean).join('\n\n');
}

/**
 * Fallback `:root` and `:root[data-theme="dark"]` design tokens and semantic
 * HTML defaults matching the `go/notes` palette. Prepended before author
 * `<style>` blocks so author styles always take precedence via the CSS cascade.
 */
const BRIEF_BASE_STYLES = `
:root {
  color-scheme: light;
  --bg: #f6f4ee;
  --sheet: #fcfbf8;
  --surface: #ffffff;
  --surface-subtle: #f3f1ea;
  --ink: #171715;
  --ink-2: #4a4842;
  --muted: #706d65;
  --border: #dcd8ce;
  --border-strong: #bdb7a9;
  --green: #1b6349;
  --accent: var(--green);
  --accent-ink: #ffffff;
  --hover: color-mix(in srgb, var(--ink) 7%, transparent);
  --error: #c43d3d;
}
:root[data-theme="dark"] {
  color-scheme: dark;
  --bg: #111315;
  --sheet: #171a1d;
  --surface: #1e2226;
  --surface-subtle: #23282d;
  --ink: #eceae4;
  --ink-2: #c2beb4;
  --muted: #8e8a80;
  --border: #2e3338;
  --border-strong: #454c54;
  --green: #6fd1ab;
  --accent: var(--green);
  --accent-ink: #0f1613;
  --hover: color-mix(in srgb, var(--ink) 9%, transparent);
  --error: #f07171;
}
*, *::before, *::after { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  background: var(--bg);
  color: var(--ink);
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Inter", "Segoe UI", Helvetica, Arial, sans-serif;
  font-size: 14px;
  line-height: 1.5;
  -webkit-font-smoothing: antialiased;
}
a { color: var(--green); }
svg { max-width: 100%; height: auto; }
img { max-width: 100%; }
pre { white-space: pre-wrap; overflow-wrap: anywhere; }
details > summary { cursor: pointer; }
table { border-collapse: collapse; }
.rp-question-card,
.rp-question-answered {
  margin: 18px 0;
  padding: 14px 16px;
  border: 1px solid var(--border);
  border-radius: 10px;
  background: var(--surface);
  color: var(--ink);
  font-size: 13.5px;
}
.rp-question-heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin: 0 0 10px;
  color: var(--muted);
  font-size: 11.5px;
  font-weight: 600;
  letter-spacing: 0.02em;
}
.rp-question-card fieldset {
  min-width: 0;
  margin: 0;
  padding: 0;
  border: 0;
}
.rp-question-card fieldset + fieldset {
  margin-top: 16px;
  padding-top: 12px;
  border-top: 1px solid var(--border);
}
.rp-question-prompt {
  margin: 0 0 6px;
  color: var(--ink);
  font-size: 14px;
  font-weight: 600;
  line-height: 1.45;
}
.rp-question-hint {
  margin: 0 0 6px;
  color: var(--muted);
  font-size: 11px;
}
.rp-question-hint-count {
  color: var(--ink);
}
.rp-question-options {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.rp-question-option,
.rp-question-skip {
  display: flex;
  align-items: flex-start;
  justify-content: flex-start;
  gap: 8px;
  width: 100%;
  padding: 7px 10px;
  border: 0;
  border-radius: 8px;
  background: transparent;
  color: var(--ink);
  font: inherit;
  text-align: left;
  cursor: pointer;
  transition: background-color 120ms;
}
.rp-question-option:hover:enabled,
.rp-question-skip:hover:enabled {
  background: var(--hover);
}
.rp-question-option[aria-pressed="true"],
.rp-question-skip[aria-pressed="true"] {
  background: color-mix(in oklch, var(--accent) 16%, transparent);
}
.rp-question-option:disabled,
.rp-question-skip:disabled {
  opacity: 0.6;
  cursor: default;
}
.rp-question-mark {
  flex: none;
  width: 1.15em;
  height: 1.15em;
  margin-top: 0.16em;
  fill: none;
  stroke: var(--muted);
  stroke-width: 1.5;
}
.rp-question-option[aria-pressed="true"] .rp-question-mark {
  stroke: var(--accent);
}
.rp-question-option[aria-pressed="true"] .rp-question-mark rect,
.rp-question-option[aria-pressed="true"] .rp-question-mark .rp-question-dot {
  fill: var(--accent);
}
.rp-question-mark path {
  stroke: var(--accent-ink);
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.rp-question-label {
  flex: 1;
  min-width: 0;
}
.rp-question-recommended {
  flex: none;
  color: var(--muted);
  font-size: 11px;
  font-weight: 500;
}
.rp-question-key {
  flex: none;
  min-width: 1.7em;
  padding: 0 0.35em;
  border-radius: 4px;
  color: var(--muted);
  font: inherit;
  font-size: 11px;
  line-height: 1.5;
  text-align: center;
  opacity: 0.72;
}
.rp-question-skip {
  padding-left: calc(10px + 1.15em + 8px);
  color: var(--muted);
  font-style: italic;
}
.rp-question-free {
  margin-top: 6px;
}
.rp-question-note {
  margin-top: 10px;
}
.rp-question-note-label {
  display: block;
  margin: 0 0 5px;
  color: var(--muted);
  font-size: 11px;
  font-weight: 500;
}
.rp-question-textarea {
  display: block;
  width: 100%;
  min-height: 36px;
  max-height: 140px;
  padding: 8px 12px;
  margin: 0;
  border: 1px solid var(--border);
  border-radius: 8px;
  background: color-mix(in srgb, var(--ink) 5%, transparent);
  color: var(--ink);
  font: inherit;
  font-size: 13px;
  line-height: 1.45;
  resize: none;
  overflow-y: auto;
}
.rp-question-textarea::placeholder {
  color: var(--muted);
}
.rp-question-textarea:focus-visible {
  outline: 1.5px solid var(--accent);
  border-color: var(--accent);
}
.rp-question-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  margin-top: 10px;
}
.rp-btn-primary,
.rp-btn-secondary {
  flex: none;
  height: 30px;
  padding: 0 14px;
  border: 0;
  border-radius: 8px;
  font: inherit;
  font-size: 13px;
  font-weight: 500;
  cursor: pointer;
  transition: background-color 120ms, color 120ms;
}
.rp-btn-primary {
  background: var(--accent);
  color: var(--accent-ink);
  margin-right: 4px;
}
.rp-btn-primary:hover:enabled {
  filter: brightness(1.06);
}
.rp-btn-secondary {
  padding: 0 10px;
  background: transparent;
  color: var(--ink-2);
}
.rp-btn-secondary:hover:enabled {
  background: var(--hover);
  color: var(--ink);
}
.rp-btn-primary:disabled,
.rp-btn-secondary:disabled {
  opacity: 0.45;
  cursor: default;
}
.rp-question-key-hint {
  margin: 6px 0 0;
  color: var(--muted);
  font-size: 10.5px;
}
.rp-question-error {
  margin: 8px 0 0;
  color: var(--error);
  font-size: 12px;
}
.rp-question-answered-row + .rp-question-answered-row {
  margin-top: 10px;
  padding-top: 10px;
  border-top: 1px solid var(--border);
}
.rp-question-answered-q {
  margin: 0 0 3px;
  color: var(--ink);
  font-size: 13px;
  font-weight: 600;
}
.rp-question-answered-v {
  margin: 0;
  color: var(--ink-2);
  font-size: 13px;
  white-space: pre-wrap;
}
.rp-question-edit {
  height: 24px;
  padding: 0 9px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: transparent;
  color: var(--muted);
  font: inherit;
  font-size: 11px;
  font-weight: 500;
  cursor: pointer;
}
.rp-question-edit:hover {
  background: var(--hover);
  color: var(--ink);
}
@media print {
  :root, :root[data-theme="dark"] {
    color-scheme: light;
    --bg: #ffffff;
    --sheet: #ffffff;
    --surface: #ffffff;
    --surface-subtle: #f5f5f4;
    --ink: #111111;
    --ink-2: #333333;
    --muted: #555555;
    --border: #d4d4d4;
    --border-strong: #a3a3a3;
  }
  .rp-question-actions,
  .rp-question-key-hint,
  .rp-question-key,
  .rp-question-edit,
  .rp-question-skip {
    display: none !important;
  }
}
`.trim();

const BRIEF_QUESTIONS_RUNTIME = `(() => {
  if (window.RiverPilotBrief) return;
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const LETTERS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ';
  const MAX_TEXT_CHARS = 2000;
  const MAX_TEXT_BYTES = 6000;
  const MAX_DATA_BYTES = 8192;
  const SLOW_HINT_MS = 6000;
  const utf8 = typeof TextEncoder !== 'undefined' ? new TextEncoder() : null;
  const byteLen = (s) => (utf8 ? utf8.encode(s).length : s.length * 3);
  const isMac = /mac/i.test(navigator.platform || '');
  const repliesDisabled = () =>
    document.documentElement.getAttribute('data-rp-replies') === 'off';

  const STORAGE_KEY = 'rp-questions';
  const AUTHOR_STATE_KEY = 'rp-brief-state';
  let nonceSeq = 0;
  const restoreListeners = [];
  const cards = [];
  const usedCardIds = new Set();
  let lastSyncedDecisions = null;

  const totalBriefQuestions = () =>
    cards.reduce((sum, card) => sum + (card.questionCount || 0), 0);

  const stripCitationMarkers = (raw) =>
    String(raw || '').replace(/\\uE200[a-z_]+\\uE202[^\\uE200\\uE201\\n]*\\uE201/g, '');

  const normalizeQText = (raw) =>
    stripCitationMarkers(raw)
      .replace(/^(?:\\s*\\[[^\\]]+\\]\\s*)+/, '')
      .replace(/^[:\\-—–\\s]+/, '')
      .replace(/\\s+/g, ' ')
      .trim()
      .toLowerCase();

  const stripQEnd = (s) => s.replace(/[?.!？。！]+$/, '').trim();

  const qTextsMatch = (a, b) => {
    const na = normalizeQText(a);
    const nb = normalizeQText(b);
    if (!na || !nb) return false;
    if (na === nb) return true;
    const pa = stripQEnd(na);
    const pb = stripQEnd(nb);
    return Boolean(pa && pb && pa === pb);
  };

  const QUAL_RE = /\\s*(?:\\([^)]*\\)|\\[[^\\]]*\\]|（[^）]*）|【[^】]*】)/g;
  const HEAD_CODE_RE = /^(?:[^\\s]+\\s+)?([a-z]|\\d{1,2})$/i;
  const BARE_CODE_RE = /^([a-z]|\\d{1,2})$/i;

  const cleanOptRaw = (raw) =>
    stripCitationMarkers(raw)
      .replace(/\\*\\*|__|\\x60/g, '')
      .replace(/\\s+/g, ' ')
      .trim();

  const splitOptHeadBody = (cleaned) => {
    let depth = 0;
    for (let i = 0; i < cleaned.length; i += 1) {
      const ch = cleaned[i];
      if (ch === '(' || ch === '[' || ch === '（' || ch === '【') {
        depth += 1;
        continue;
      }
      if (ch === ')' || ch === ']' || ch === '）' || ch === '】') {
        if (depth > 0) {
          depth -= 1;
          continue;
        }
        if (ch === ')' && i + 1 < cleaned.length && /\\s/.test(cleaned[i + 1])) {
          const h = cleaned.slice(0, i).trim();
          const b = cleaned.slice(i + 1).trim();
          if (h && b) return [h, b];
        }
        continue;
      }
      if (depth > 0) continue;
      if (ch === ':' || ch === '：' || ch === '—' || ch === '–') {
        const h = cleaned.slice(0, i).trim();
        const b = cleaned.slice(i + 1).trim();
        if (h && b) return [h, b];
      } else if (ch === '.' && i + 1 < cleaned.length && /\\s/.test(cleaned[i + 1])) {
        const h = cleaned.slice(0, i).trim();
        const b = cleaned.slice(i + 1).trim();
        if (h && b) return [h, b];
      } else if (
        ch === '-' &&
        i > 0 &&
        i + 1 < cleaned.length &&
        /\\s/.test(cleaned[i - 1]) &&
        /\\s/.test(cleaned[i + 1])
      ) {
        const h = cleaned.slice(0, i).trim();
        const b = cleaned.slice(i + 1).trim();
        if (h && b) return [h, b];
      }
    }
    return null;
  };

  const parseOptLabel = (raw) => {
    const cleaned = cleanOptRaw(raw);
    const full = cleaned.toLowerCase();
    const split = splitOptHeadBody(cleaned);
    if (split) {
      const head = split[0].replace(QUAL_RE, '').replace(/\\s+/g, ' ').trim();
      const body = split[1].replace(/\\s+/g, ' ').trim().toLowerCase();
      const code = HEAD_CODE_RE.exec(head);
      if (code) return { full, prefix: code[1].toLowerCase(), body };
      return { full, prefix: null, body: full };
    }
    const headOnly = cleaned.replace(QUAL_RE, '').replace(/\\s+/g, ' ').trim();
    const codeOnly = BARE_CODE_RE.exec(headOnly);
    if (codeOnly) return { full, prefix: codeOnly[1].toLowerCase(), body: '' };
    return { full, prefix: null, body: full };
  };

  const matchOptLabel = (source, targets) => {
    if (!Array.isArray(targets) || !targets.length) return null;
    const exact = targets.find((t) => t === source);
    if (exact !== undefined) return exact;
    const ps = parseOptLabel(source);
    const pt = targets.map((raw) => ({ raw, p: parseOptLabel(raw) }));
    const fullHits = pt.filter((e) => e.p.full === ps.full);
    if (fullHits.length === 1) return fullHits[0].raw;
    if (ps.body) {
      const bodyHits = pt.filter((e) => e.p.body && e.p.body === ps.body);
      if (bodyHits.length === 1) return bodyHits[0].raw;
    }
    if (ps.prefix) {
      const prefixHits = pt.filter(
        (e) => e.p.prefix === ps.prefix && (!ps.body || !e.p.body),
      );
      if (prefixHits.length === 1) return prefixHits[0].raw;
    }
    return null;
  };

  const optListsMatch = (a, b) => {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length < 2 || a.length !== b.length) return false;
    const used = new Set();
    for (const opt of a) {
      const hit = matchOptLabel(opt, b);
      if (!hit || used.has(hit)) return false;
      used.add(hit);
    }
    return used.size === b.length;
  };

  const readOptId = (obj, key) =>
    obj && typeof obj[key] === 'string' && obj[key].trim() ? obj[key].trim() : '';

  const cloneObj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? { ...v } : {});

  const readStorageObj = (key) => {
    try {
      const raw = window.localStorage && window.localStorage.getItem(key);
      if (!raw) return {};
      const parsed = JSON.parse(raw);
      return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {};
    } catch {
      return {};
    }
  };

  const writeStorageObj = (key, obj) => {
    try {
      if (!window.localStorage) return false;
      if (!obj || Object.keys(obj).length === 0) {
        window.localStorage.removeItem(key);
      } else {
        window.localStorage.setItem(key, JSON.stringify(obj));
      }
      return true;
    } catch {
      return false;
    }
  };

  // Hydrate synchronously from native persisted window.localStorage on boot.
  let stateBag = readStorageObj(STORAGE_KEY);

  const refreshBag = () => {
    stateBag = readStorageObj(STORAGE_KEY);
    return stateBag;
  };

  const persistBag = () => writeStorageObj(STORAGE_KEY, stateBag);

  const getCardStore = (cardId) => {
    const all = cloneObj(refreshBag()._rpQuestions);
    return cloneObj(all[cardId]);
  };

  const MAX_RETIRED_CARDS = 8;
  const MAX_STATE_BAG_BYTES = 48 * 1024;
  const MAX_STATE_BAG_KEYS = 800;
  const MAX_STATE_BAG_NODES = 3200;

  const fitsStateBudget = (obj) => {
    if (byteLen(JSON.stringify(obj)) > MAX_STATE_BAG_BYTES) return false;
    let keys = 0;
    let nodes = 0;
    const stack = [obj];
    while (stack.length) {
      const cur = stack.pop();
      nodes += 1;
      if (nodes > MAX_STATE_BAG_NODES) return false;
      if (Array.isArray(cur)) {
        for (let i = 0; i < cur.length; i += 1) stack.push(cur[i]);
      } else if (cur && typeof cur === 'object') {
        const own = Object.keys(cur);
        keys += own.length;
        if (keys > MAX_STATE_BAG_KEYS) return false;
        for (let i = 0; i < own.length; i += 1) stack.push(cur[own[i]]);
      }
    }
    return true;
  };

  const hasUnresolvedRecovery = (entry) => {
    const e = cloneObj(entry);
    return Boolean(
      (e.pending && typeof e.pending === 'object') ||
        (e.recovered && typeof e.recovered === 'object') ||
        (Array.isArray(e.retryable) && e.retryable.length > 0),
    );
  };

  const setCardStore = (cardId, next) => {
    const prevAll = cloneObj(stateBag._rpQuestions);
    const activeEntries = {};
    const retiredUnresolved = [];
    const retiredResolved = [];
    for (const [key, val] of Object.entries(prevAll)) {
      if (key === cardId) continue;
      if (usedCardIds.has(key)) {
        activeEntries[key] = val;
      } else if (hasUnresolvedRecovery(val)) {
        retiredUnresolved.push([key, val]);
      } else {
        retiredResolved.push([key, val]);
      }
    }
    activeEntries[cardId] = next;
    // Keep all unresolved retired cards plus up to MAX_RETIRED_CARDS recent
    // resolved retired cards; drop oldest resolved retired cards one by one
    // until bytes, keys, and nodes all fit safely within pageState limits.
    const recentResolved = retiredResolved.slice(-MAX_RETIRED_CARDS);
    let candidate = null;
    for (let drop = 0; drop <= recentResolved.length; drop += 1) {
      const combined = { ...activeEntries };
      for (const [k, v] of retiredUnresolved) combined[k] = v;
      for (const [k, v] of recentResolved.slice(drop)) combined[k] = v;
      candidate = { ...stateBag, _rpQuestions: combined };
      if (fitsStateBudget(candidate)) break;
    }
    stateBag = candidate;
    return persistBag();
  };

  const allocateCardId = (preferred) => {
    let candidate = preferred;
    let suffix = 2;
    while (usedCardIds.has(candidate)) {
      candidate = preferred + '-' + suffix;
      suffix += 1;
    }
    usedCardIds.add(candidate);
    return candidate;
  };

  const fingerprintQuestions = (qs, cardBindings) => {
    const hasBindings =
      Boolean(cardBindings && (cardBindings.decisionId || cardBindings.needId || cardBindings.questionId)) ||
      qs.some((q) => Boolean(q.decisionId || q.needId || q.questionId));
    const base = qs.map((q) =>
      hasBindings
        ? [
            q.id,
            q.question,
            q.options,
            q.multiple,
            q.decisionId || '',
            q.needId || '',
            q.questionId || '',
          ]
        : [q.id, q.question, q.options, q.multiple],
    );
    return JSON.stringify(
      hasBindings
        ? {
            card: [
              cardBindings?.decisionId || '',
              cardBindings?.needId || '',
              cardBindings?.questionId || '',
            ],
            questions: base,
          }
        : base,
    );
  };

  const makeMark = (multiple, checked) => {
    const svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('class', 'rp-question-mark');
    svg.setAttribute('viewBox', '0 0 16 16');
    svg.setAttribute('aria-hidden', 'true');
    if (multiple) {
      const rect = document.createElementNS(SVG_NS, 'rect');
      rect.setAttribute('x', '1.25');
      rect.setAttribute('y', '1.25');
      rect.setAttribute('width', '13.5');
      rect.setAttribute('height', '13.5');
      rect.setAttribute('rx', '3');
      svg.appendChild(rect);
      if (checked) {
        const path = document.createElementNS(SVG_NS, 'path');
        path.setAttribute('d', 'm4.6 8.3 2.3 2.3 4.6-4.9');
        svg.appendChild(path);
      }
    } else {
      const circle = document.createElementNS(SVG_NS, 'circle');
      circle.setAttribute('cx', '8');
      circle.setAttribute('cy', '8');
      circle.setAttribute('r', '6.75');
      svg.appendChild(circle);
      if (checked) {
        const dot = document.createElementNS(SVG_NS, 'circle');
        dot.setAttribute('class', 'rp-question-dot');
        dot.setAttribute('cx', '8');
        dot.setAttribute('cy', '8');
        dot.setAttribute('r', '3.25');
        svg.appendChild(dot);
      }
    }
    return svg;
  };

  const fitTextarea = (el) => {
    el.style.height = 'auto';
    el.style.height = Math.max(34, Math.min(el.scrollHeight, 140)) + 'px';
  };

  const mountQuestions = (container, rawSpec, fallbackIndex) => {
    if (!container) return null;
    const spec = Array.isArray(rawSpec) ? { questions: rawSpec } : cloneObj(rawSpec);
    const rawList = Array.isArray(spec.questions) ? spec.questions : [];
    const questions = rawList
      .map((item, idx) => {
        if (!item || typeof item !== 'object') return null;
        const text = typeof item.question === 'string' ? item.question.trim() : '';
        if (!text) return null;
        const id = typeof item.id === 'string' && item.id.trim() ? item.id.trim() : 'q' + (idx + 1);
        const options = Array.isArray(item.options)
          ? item.options.filter((o) => typeof o === 'string' && o.trim()).map((o) => o.trim())
          : [];
        const recommendation =
          typeof item.recommendation === 'string' && item.recommendation.trim()
            ? item.recommendation.trim()
            : '';
        return {
          id,
          question: text,
          options,
          multiple: Boolean(item.multiple),
          recommendation,
          needId: readOptId(item, 'needId'),
          decisionId: readOptId(item, 'decisionId'),
          questionId: readOptId(item, 'questionId'),
          placeholder:
            typeof item.placeholder === 'string' && item.placeholder.trim()
              ? item.placeholder.trim()
              : 'Your answer…',
        };
      })
      .filter(Boolean);
    if (!questions.length) return null;

    const cardDecisionId = readOptId(spec, 'decisionId');
    const cardNeedId = readOptId(spec, 'needId');
    const cardQuestionId = readOptId(spec, 'questionId');

    const rawCardId =
      typeof spec.id === 'string' && spec.id.trim()
        ? spec.id.trim()
        : container.getAttribute('data-rp-questions') || 'card-' + (fallbackIndex + 1);
    const cardId = allocateCardId(rawCardId);
    const fingerprint = fingerprintQuestions(questions, {
      decisionId: cardDecisionId,
      needId: cardNeedId,
      questionId: cardQuestionId,
    });
    const cardFp = (() => {
      let h1 = 0x811c9dc5;
      let h2 = 0x9e3779b1;
      for (let i = 0; i < fingerprint.length; i += 1) {
        const c = fingerprint.charCodeAt(i);
        h1 = Math.imul(h1 ^ c, 0x01000193);
        h2 = Math.imul(h2 ^ (c + i), 0x85ebca6b);
      }
      return (h1 >>> 0).toString(16).padStart(8, '0') + (h2 >>> 0).toString(16).padStart(8, '0');
    })();
    const noteLabelText =
      typeof spec.noteLabel === 'string' && spec.noteLabel.trim()
        ? spec.noteLabel.trim()
        : 'Additional note';
    const notePlaceholder =
      typeof spec.notePlaceholder === 'string' && spec.notePlaceholder.trim()
        ? spec.notePlaceholder.trim()
        : 'Answer or details…';

    const emptyAnswers = () => {
      const out = {};
      for (const q of questions) out[q.id] = { selected: [], text: '', skipped: false };
      return out;
    };

    let answers = emptyAnswers();
    let note = '';
    let status = 'open';
    let explained = false;
    let dirty = false;
    let pendingAction = null;
    let activeNonce = null;
    let lastRecovered = null;
    let slowHint = false;
    let slowTimer = null;
    let errorMsg = '';
    let recoveredWithoutSnapshot = false;
    // Matches MAX_RECORDED_ACKS_PER_DOC (32) in HtmlPreview.tsx so no replayed
    // historical ack can outlive a card's record of already-applied nonces.
    const MAX_APPLIED_NONCES = 32;
    let appliedNonces = [];
    let completedByNonce = null;
    let appliedDecisionTokens = {};
    let appliedDecisionQids = {};
    let autoResolvedFromSync = false;
    let preSyncDraft = null;
    let preSyncQuestionDrafts = {};
    let preSyncNote = null;
    let syncedAnswerSnapshots = {};
    let completedOutboxSnapshots = {};
    let completedOutboxNoteSnapshot = null;
    let refusedDuringPending = new Set();
    let latestMatchedState = {};
    const trackedNonces = new Map();

    const answerSignature = (a) =>
      JSON.stringify({
        selected: Array.isArray(a?.selected) ? [...a.selected] : [],
        text: typeof a?.text === 'string' ? a.text.trim() : '',
        skipped: a?.skipped === true,
      });

    const cloneSingleAnswer = (a) => ({
      selected: Array.isArray(a?.selected) ? [...a.selected] : [],
      text: typeof a?.text === 'string' ? a.text : '',
      skipped: a?.skipped === true,
    });

    const IGNORED_SIGNATURE = answerSignature({ selected: [], text: '', skipped: true });

    const effectiveCompletedQuestionIds = (forAction) => {
      const done = new Set();
      for (const q of questions) {
        const curSig = forAction === 'ignore' ? IGNORED_SIGNATURE : answerSignature(answers[q.id]);
        const outboxSnap = completedOutboxSnapshots[q.id];
        const syncedSnap = syncedAnswerSnapshots[q.id];
        if (
          (typeof outboxSnap === 'string' && outboxSnap && outboxSnap === curSig) ||
          (typeof syncedSnap === 'string' && syncedSnap && syncedSnap === curSig)
        ) {
          done.add(q.id);
        }
      }
      return [...done];
    };

    const recordAppliedNonce = (nonce) => {
      if (typeof nonce !== 'string' || !nonce) return;
      appliedNonces = [...appliedNonces.filter((n) => n !== nonce), nonce].slice(
        -MAX_APPLIED_NONCES,
      );
    };

    const trimToLimit = (str, maxChars, maxBytes) => {
      const chars = [...str];
      let end = Math.min(chars.length, maxChars);
      let out = chars.slice(0, end).join('');
      while (end > 0 && byteLen(out) > maxBytes) {
        end -= 1;
        out = chars.slice(0, end).join('');
      }
      return out;
    };

    const normalizeSaved = (saved) => {
      if (saved.fingerprint && saved.fingerprint !== fingerprint) {
        answers = emptyAnswers();
        note = '';
        status = 'open';
        explained = false;
        recoveredWithoutSnapshot = false;
        appliedNonces = [];
        completedByNonce = null;
        appliedDecisionTokens = {};
        appliedDecisionQids = {};
        autoResolvedFromSync = false;
        preSyncDraft = null;
        preSyncQuestionDrafts = {};
        preSyncNote = null;
        syncedAnswerSnapshots = {};
        completedOutboxSnapshots = {};
        completedOutboxNoteSnapshot = null;
        return;
      }
      const next = emptyAnswers();
      const rawAns = cloneObj(saved.answers);
      for (const q of questions) {
        const entry = cloneObj(rawAns[q.id]);
        const allowed = q.options.length ? new Set(q.options) : null;
        const sel = Array.isArray(entry.selected)
          ? entry.selected.filter((v) => typeof v === 'string' && (!allowed || allowed.has(v)))
          : [];
        next[q.id] = {
          selected: !q.multiple && sel.length > 1 ? [sel[0]] : sel,
          text: typeof entry.text === 'string' ? entry.text : '',
          skipped: entry.skipped === true,
        };
      }
      answers = next;
      note = typeof saved.note === 'string' ? saved.note : '';
      status =
        saved.status === 'answered' || saved.status === 'skipped' ? saved.status : 'open';
      explained = saved.explained === true;
      recoveredWithoutSnapshot =
        status === 'answered' && saved.recoveredWithoutSnapshot === true;
      appliedNonces = Array.isArray(saved.appliedNonces)
        ? saved.appliedNonces
            .filter((n) => typeof n === 'string' && n)
            .slice(-MAX_APPLIED_NONCES)
        : [];
      completedByNonce =
        status !== 'open' && typeof saved.completedByNonce === 'string' && saved.completedByNonce
          ? saved.completedByNonce
          : null;
      appliedDecisionTokens = {};
      if (saved.appliedDecisionTokens && typeof saved.appliedDecisionTokens === 'object') {
        for (const q of questions) {
          const tok = saved.appliedDecisionTokens[q.id];
          if (typeof tok === 'string' && tok) appliedDecisionTokens[q.id] = tok;
        }
      }
      appliedDecisionQids = {};
      if (saved.appliedDecisionQids && typeof saved.appliedDecisionQids === 'object') {
        for (const q of questions) {
          const qid = saved.appliedDecisionQids[q.id];
          if (typeof qid === 'string' && qid) appliedDecisionQids[q.id] = qid;
        }
      }
      autoResolvedFromSync = saved.autoResolvedFromSync === true;
      preSyncDraft =
        saved.preSyncDraft && typeof saved.preSyncDraft === 'object' && saved.preSyncDraft.answers
          ? {
              answers: cloneAnswers(saved.preSyncDraft.answers),
              note: typeof saved.preSyncDraft.note === 'string' ? saved.preSyncDraft.note : '',
            }
          : null;
      preSyncQuestionDrafts = {};
      if (saved.preSyncQuestionDrafts && typeof saved.preSyncQuestionDrafts === 'object') {
        for (const q of questions) {
          const d = saved.preSyncQuestionDrafts[q.id];
          if (d && typeof d === 'object') preSyncQuestionDrafts[q.id] = cloneSingleAnswer(d);
        }
      }
      preSyncNote = typeof saved.preSyncNote === 'string' ? saved.preSyncNote : null;
      syncedAnswerSnapshots = {};
      if (saved.syncedAnswerSnapshots && typeof saved.syncedAnswerSnapshots === 'object') {
        for (const q of questions) {
          const snap = saved.syncedAnswerSnapshots[q.id];
          if (typeof snap === 'string' && snap) syncedAnswerSnapshots[q.id] = snap;
        }
      }
      completedOutboxSnapshots = {};
      if (saved.completedOutboxSnapshots && typeof saved.completedOutboxSnapshots === 'object') {
        for (const q of questions) {
          const snap = saved.completedOutboxSnapshots[q.id];
          if (typeof snap === 'string' && snap) completedOutboxSnapshots[q.id] = snap;
        }
      }
      completedOutboxNoteSnapshot =
        typeof saved.completedOutboxNoteSnapshot === 'string' && saved.completedOutboxNoteSnapshot
          ? saved.completedOutboxNoteSnapshot
          : null;
      const restoreEntry = (rawEntry) => {
        const entry = cloneObj(rawEntry);
        if (
          typeof entry.nonce !== 'string' ||
          !entry.nonce ||
          (entry.action !== 'send' && entry.action !== 'ignore' && entry.action !== 'explain')
        ) {
          return null;
        }
        const snap = entry.snapshot ? cloneObj(entry.snapshot) : null;
        const normalizedSnap =
          snap && snap.answers
            ? {
                answers: cloneAnswers(snap.answers),
                note: typeof snap.note === 'string' ? snap.note : '',
              }
            : null;
        return { nonce: entry.nonce, action: entry.action, snapshot: normalizedSnap };
      };
      if (Array.isArray(saved.retryable)) {
        for (const item of saved.retryable) {
          const parsed = restoreEntry(item);
          if (parsed) {
            trackedNonces.set(parsed.nonce, { action: parsed.action, snapshot: parsed.snapshot });
          }
        }
      }
      const savedPending = restoreEntry(saved.pending);
      if (status === 'open' && savedPending) {
        pendingAction = savedPending.action;
        activeNonce = savedPending.nonce;
        trackedNonces.set(savedPending.nonce, {
          action: savedPending.action,
          snapshot: savedPending.snapshot,
        });
      }
      const savedRecovered = cloneObj(saved.recovered);
      if (
        status === 'open' &&
        typeof savedRecovered.key === 'string' &&
        typeof savedRecovered.nonce === 'string' &&
        savedRecovered.nonce
      ) {
        const parsedRec = restoreEntry(savedRecovered);
        lastRecovered = {
          key: savedRecovered.key,
          nonce: savedRecovered.nonce,
          action: parsedRec ? parsedRec.action : 'send',
          snapshot: parsedRec ? parsedRec.snapshot : null,
        };
        trackedNonces.set(lastRecovered.nonce, {
          action: lastRecovered.action,
          snapshot: lastRecovered.snapshot,
        });
      }
    };

    const save = () => {
      dirty = true;
      const pendingEntry =
        pendingAction && activeNonce && trackedNonces.has(activeNonce)
          ? {
              nonce: activeNonce,
              action: pendingAction,
              snapshot: trackedNonces.get(activeNonce).snapshot,
            }
          : null;
      const retryable = [];
      for (const [nonce, val] of trackedNonces.entries()) {
        if (nonce === activeNonce || (lastRecovered && nonce === lastRecovered.nonce)) continue;
        retryable.push({ nonce, action: val.action, snapshot: val.snapshot });
      }
      const boundedRetryable = retryable.slice(-8);
      return setCardStore(cardId, {
        fingerprint,
        answers,
        note,
        status,
        explained,
        ...(recoveredWithoutSnapshot ? { recoveredWithoutSnapshot: true } : {}),
        ...(appliedNonces.length ? { appliedNonces } : {}),
        ...(completedByNonce ? { completedByNonce } : {}),
        ...(Object.keys(appliedDecisionTokens).length ? { appliedDecisionTokens } : {}),
        ...(Object.keys(appliedDecisionQids).length ? { appliedDecisionQids } : {}),
        ...(autoResolvedFromSync ? { autoResolvedFromSync: true } : {}),
        ...(preSyncDraft ? { preSyncDraft } : {}),
        ...(Object.keys(preSyncQuestionDrafts).length ? { preSyncQuestionDrafts } : {}),
        ...(preSyncNote !== null ? { preSyncNote } : {}),
        ...(Object.keys(syncedAnswerSnapshots).length ? { syncedAnswerSnapshots } : {}),
        ...(Object.keys(completedOutboxSnapshots).length ? { completedOutboxSnapshots } : {}),
        ...(completedOutboxNoteSnapshot ? { completedOutboxNoteSnapshot } : {}),
        ...(pendingEntry ? { pending: pendingEntry } : {}),
        ...(boundedRetryable.length ? { retryable: boundedRetryable } : {}),
        ...(lastRecovered ? { recovered: lastRecovered } : {}),
      });
    };

    const isComplete = () => {
      if (questions.length === 1) {
        const a = answers[questions[0].id];
        return Boolean(
          a.selected.length > 0 || a.text.trim().length > 0 || a.skipped || note.trim().length > 0,
        );
      }
      return questions.every((q) => {
        const a = answers[q.id];
        return a.selected.length > 0 || a.text.trim().length > 0 || a.skipped;
      });
    };

    const clearSlowTimer = () => {
      if (slowTimer !== null) {
        clearTimeout(slowTimer);
        slowTimer = null;
      }
      slowHint = false;
    };

    const cloneAnswers = (src) => {
      const out = {};
      for (const q of questions) {
        const cur = src[q.id] || { selected: [], text: '', skipped: false };
        out[q.id] = {
          selected: [...cur.selected],
          text: cur.text,
          skipped: cur.skipped === true,
        };
      }
      return out;
    };

    const startPending = (action, snapshot) => {
      clearSlowTimer();
      let reusableNonce = null;
      const payloadKey = action + ':' + JSON.stringify(snapshot || null);
      if (lastRecovered && lastRecovered.key === payloadKey && lastRecovered.nonce) {
        reusableNonce = lastRecovered.nonce;
        lastRecovered = null;
      }
      nonceSeq += 1;
      const nonce =
        reusableNonce || 'rpb:' + nonceSeq + ':' + Math.random().toString(36).slice(2, 10);
      pendingAction = action;
      activeNonce = nonce;
      refusedDuringPending = new Set();
      trackedNonces.set(nonce, { action, snapshot: snapshot || null });
      errorMsg = '';
      if (!save()) {
        errorMsg = 'Could not save draft state; sending reply anyway.';
      }
      slowTimer = setTimeout(() => {
        if (activeNonce !== nonce) return;
        slowHint = true;
        render();
      }, SLOW_HINT_MS);
      render();
      return nonce;
    };

    const triggerSend = () => {
      if (repliesDisabled() || pendingAction || !isComplete()) return;
      const completedIds = effectiveCompletedQuestionIds('send');
      const completedSet = new Set(completedIds);
      const unsentQuestions = questions.filter((q) => !completedSet.has(q.id));
      const summaryQuestions = unsentQuestions.length > 0 ? unsentQuestions : questions;
      const lines = [];
      const labelLimit =
        summaryQuestions.length > 1
          ? Math.max(24, Math.min(80, Math.floor(1400 / summaryQuestions.length)))
          : 80;
      for (const q of summaryQuestions) {
        const a = answers[q.id];
        const parts = [...a.selected, a.text.trim()].filter(Boolean);
        const value = a.skipped ? 'Skipped' : parts.join(' · ');
        if (summaryQuestions.length > 1) {
          const shortQ =
            [...q.question].length > labelLimit
              ? [...q.question].slice(0, labelLimit - 1).join('').trimEnd() + '…'
              : q.question;
          lines.push(shortQ + ': ' + (value || '—'));
        } else if (value) {
          lines.push(value);
        }
      }
      const trimmedNote = note.trim();
      if (trimmedNote) {
        lines.push(
          summaryQuestions.length > 1 || lines.length > 0
            ? noteLabelText + ': ' + trimmedNote
            : trimmedNote,
        );
      }
      const text = lines.join('\\n');
      if (!text.trim()) return;
      if ([...text].length > MAX_TEXT_CHARS || byteLen(text) > MAX_TEXT_BYTES) {
        errorMsg = 'Reply exceeds the 2,000-character limit; shorten your reply or note before sending.';
        render();
        return;
      }
      const buildAnswers = (includeQuestion, includeOptions) =>
        questions.map((q) => {
          const a = answers[q.id];
          return {
            id: q.id,
            ...(includeQuestion ? { question: trimToLimit(q.question, 160, 480) } : {}),
            ...(includeOptions && q.options.length ? { options: q.options } : {}),
            ...(q.needId ? { needId: q.needId } : {}),
            ...(q.decisionId ? { decisionId: q.decisionId } : {}),
            ...(q.questionId ? { questionId: q.questionId } : {}),
            selected: [...a.selected],
            ...(a.text.trim() ? { text: a.text.trim() } : {}),
            ...(a.skipped ? { skipped: true } : {}),
          };
        });
      const noteAlreadyDelivered = Boolean(
        trimmedNote && completedOutboxNoteSnapshot !== null && completedOutboxNoteSnapshot === trimmedNote,
      );
      const baseMeta = {
        action: 'send',
        cardId,
        cardFp,
        briefQuestionCount: totalBriefQuestions(),
        ...(cardDecisionId ? { decisionId: cardDecisionId } : {}),
        ...(cardNeedId ? { needId: cardNeedId } : {}),
        ...(cardQuestionId ? { questionId: cardQuestionId } : {}),
        ...(completedIds.length ? { completedQuestionIds: completedIds } : {}),
        ...(noteAlreadyDelivered ? { noteDelivered: true } : {}),
        ...(trimmedNote ? { note: trimmedNote } : {}),
      };
      let data = { ...baseMeta, answers: buildAnswers(true, true) };
      if (byteLen(JSON.stringify(data)) > MAX_DATA_BYTES) {
        data = { ...baseMeta, answers: buildAnswers(true, false) };
      }
      if (byteLen(JSON.stringify(data)) > MAX_DATA_BYTES) {
        data = { ...baseMeta, answers: buildAnswers(false, false) };
      }
      if (byteLen(JSON.stringify(data)) > MAX_DATA_BYTES) {
        errorMsg = 'Selection exceeds the structured payload size limit; shorten your reply.';
        render();
        return;
      }
      const nonce = startPending('send', {
        answers: cloneAnswers(answers),
        note,
      });
      window.parent.postMessage(
        { type: 'river-pilot.reply', action: 'send', text, data, nonce },
        '*',
      );
    };

    const triggerIgnore = () => {
      if (repliesDisabled() || pendingAction) return;
      const qs = questions.slice(0, 24).map((q) => trimToLimit(q.question, 500, 2000));
      const rawText =
        qs.length === 1 ? 'Ignored: ' + qs[0] : 'Ignored ' + qs.length + ' questions';
      const text = trimToLimit(rawText, MAX_TEXT_CHARS, MAX_TEXT_BYTES);
      const completedIgnoreIds = effectiveCompletedQuestionIds('ignore');
      const ignoreBase = {
        action: 'ignore',
        skipped: true,
        cardId,
        cardFp,
        briefQuestionCount: totalBriefQuestions(),
        ...(cardDecisionId ? { decisionId: cardDecisionId } : {}),
        ...(cardNeedId ? { needId: cardNeedId } : {}),
        ...(cardQuestionId ? { questionId: cardQuestionId } : {}),
        ...(completedIgnoreIds.length ? { completedQuestionIds: completedIgnoreIds } : {}),
      };
      const buildIgnoreItems = (includeQuestion, includeOptions) =>
        questions.map((q) => ({
          id: q.id,
          ...(includeQuestion ? { question: trimToLimit(q.question, 160, 480) } : {}),
          ...(includeOptions && q.options.length ? { options: q.options } : {}),
          ...(q.needId ? { needId: q.needId } : {}),
          ...(q.decisionId ? { decisionId: q.decisionId } : {}),
          ...(q.questionId ? { questionId: q.questionId } : {}),
        }));
      const compactItems = buildIgnoreItems(false, false);
      const boundedQsFor = (baseObj) => {
        const out = [];
        for (const q of qs) {
          const candidate = [...out, q];
          if (byteLen(JSON.stringify({ ...baseObj, questions: candidate })) > MAX_DATA_BYTES) {
            break;
          }
          out.push(q);
        }
        return out;
      };
      const boundedQs = boundedQsFor(ignoreBase);
      let data = { ...ignoreBase, questions: boundedQs, items: buildIgnoreItems(true, true) };
      if (byteLen(JSON.stringify(data)) > MAX_DATA_BYTES) {
        data = { ...ignoreBase, questions: boundedQs, items: buildIgnoreItems(true, false) };
      }
      if (byteLen(JSON.stringify(data)) > MAX_DATA_BYTES) {
        data = { ...ignoreBase, questions: boundedQs, items: compactItems };
      }
      if (byteLen(JSON.stringify(data)) > MAX_DATA_BYTES) {
        // Shrink redundant questions text first so per-question IDs and
        // explicit decision bindings for every question in items are preserved.
        const shrunkQs = boundedQsFor({ ...ignoreBase, items: compactItems });
        data = { ...ignoreBase, questions: shrunkQs, items: compactItems };
      }
      if (byteLen(JSON.stringify(data)) > MAX_DATA_BYTES) {
        data = { ...ignoreBase, questions: [], items: compactItems };
      }
      if (byteLen(JSON.stringify(data)) > MAX_DATA_BYTES) {
        errorMsg = 'Card payload exceeds the structured payload size limit.';
        render();
        return;
      }
      const nonce = startPending('ignore');
      window.parent.postMessage(
        { type: 'river-pilot.reply', action: 'ignore', text, data, nonce },
        '*',
      );
    };

    const triggerExplain = () => {
      if (repliesDisabled() || pendingAction || explained) return;
      const qs = questions
        .slice(0, 24)
        .map((q) => trimToLimit(q.question, 500, 2000))
        .filter(Boolean);
      if (!qs.length) return;
      const nonce = startPending('explain');
      window.parent.postMessage(
        { type: 'river-pilot.explain', questions: qs, nonce, cardId, cardFp },
        '*',
      );
    };

    const handleAck = (ackStatus, ackNonce, ackMeta) => {
      let entry = null;
      if (typeof ackNonce === 'string' && ackNonce) {
        if (trackedNonces.has(ackNonce)) {
          entry = trackedNonces.get(ackNonce);
          if (ackStatus === 'sent' || ackStatus === 'dismissed' || ackStatus === 'limited') {
            trackedNonces.delete(ackNonce);
          }
          if (activeNonce === ackNonce) {
            pendingAction = null;
            activeNonce = null;
            clearSlowTimer();
          }
        } else if (
          ackStatus === 'sent' &&
          !appliedNonces.includes(ackNonce) &&
          ackMeta &&
          ackMeta.cardId === cardId &&
          (!ackMeta.cardFp || ackMeta.cardFp === cardFp)
        ) {
          // Host-side recovery fallback: if the app crashed during the native
          // localStorage shim's 50 ms async flush window, the iframe restored
          // open without trackedNonces, while the host's synchronous ledger
          // still holds (cardId, cardFp, cardAction) for the delivered send.
          // Ignore nonces already applied earlier so replayed acks never
          // overwrite a reopened Edit/Reopen draft.
          entry = {
            action: ackMeta.cardAction || 'send',
            snapshot: null,
            fromHostFallback: true,
          };
        } else if (
          ackStatus === 'failed' &&
          completedByNonce &&
          ackNonce === completedByNonce &&
          appliedNonces.includes(ackNonce)
        ) {
          // Host downgraded the exact submission that owns the current completed
          // state after a later refusal (e.g. crash recovery before optimistic
          // token flush): remove it so the card reopens cleanly for retry.
          appliedNonces = appliedNonces.filter((n) => n !== ackNonce);
          entry = {
            action: (ackMeta && ackMeta.cardAction) || 'send',
            snapshot: { answers: cloneAnswers(answers), note },
          };
        } else {
          return false;
        }
      } else {
        if (!pendingAction) return false;
        entry = activeNonce ? trackedNonces.get(activeNonce) : { action: pendingAction, snapshot: null };
        if (activeNonce) trackedNonces.delete(activeNonce);
        pendingAction = null;
        activeNonce = null;
        clearSlowTimer();
      }
      const action = entry && entry.action;
      const recordDeliveredChatPortion = () => {
        if (!ackMeta || ackMeta.chatDelivered !== true) return;
        const srcAnswers = (entry && entry.snapshot && entry.snapshot.answers) || answers;
        const srcNote =
          entry && entry.snapshot && typeof entry.snapshot.note === 'string'
            ? entry.snapshot.note
            : note;
        let hasBriefOnly = false;
        let hasNonSkippedLinked = false;
        for (const q of questions) {
          const srcA = srcAnswers[q.id] || answers[q.id];
          if (!latestMatchedState[q.id]) {
            hasBriefOnly = true;
            completedOutboxSnapshots[q.id] =
              entry && entry.action === 'ignore' ? IGNORED_SIGNATURE : answerSignature(srcA);
          } else if (!srcA.skipped) {
            hasNonSkippedLinked = true;
          }
        }
        if (
          (!entry || entry.action === 'send') &&
          srcNote.trim() &&
          (hasBriefOnly || !hasNonSkippedLinked)
        ) {
          completedOutboxNoteSnapshot = srcNote.trim();
        }
      };
      if (ackStatus === 'sent') {
        recordAppliedNonce(ackNonce);
        if (lastRecovered && (!ackNonce || lastRecovered.nonce === ackNonce)) {
          lastRecovered = null;
        }
        if (action === 'send') {
          if (refusedDuringPending.size > 0) {
            if (entry && entry.snapshot) {
              answers = cloneAnswers(entry.snapshot.answers);
              note = entry.snapshot.note;
            }
            for (const q of questions) {
              if (!refusedDuringPending.has(q.id) && latestMatchedState[q.id] !== 'open') {
                completedOutboxSnapshots[q.id] = answerSignature(answers[q.id]);
              }
            }
            refusedDuringPending = new Set();
            status = 'open';
            autoResolvedFromSync = false;
            preSyncDraft = null;
            recoveredWithoutSnapshot = false;
            errorMsg = 'A linked decision answer was not accepted. Review and try again.';
          } else {
            if (entry && entry.snapshot) {
              answers = cloneAnswers(entry.snapshot.answers);
              note = entry.snapshot.note;
              if (!preSyncDraft) {
                preSyncDraft = {
                  answers: cloneAnswers(entry.snapshot.answers),
                  note: entry.snapshot.note,
                };
              }
              recoveredWithoutSnapshot = false;
            } else if (entry && entry.fromHostFallback) {
              recoveredWithoutSnapshot = true;
            } else {
              recoveredWithoutSnapshot = false;
            }
            status = 'answered';
            completedByNonce = typeof ackNonce === 'string' && ackNonce ? ackNonce : null;
            trackedNonces.clear();
            errorMsg = '';
          }
        } else if (action === 'ignore') {
          if (refusedDuringPending.size > 0) {
            for (const q of questions) {
              if (!refusedDuringPending.has(q.id) && latestMatchedState[q.id] !== 'open') {
                completedOutboxSnapshots[q.id] = IGNORED_SIGNATURE;
              }
            }
            refusedDuringPending = new Set();
            status = 'open';
            autoResolvedFromSync = false;
            preSyncDraft = null;
            recoveredWithoutSnapshot = false;
            errorMsg = 'A linked decision action was not accepted. Review and try again.';
          } else {
            if (!preSyncDraft) {
              preSyncDraft = { answers: cloneAnswers(answers), note };
            }
            status = 'skipped';
            completedByNonce = typeof ackNonce === 'string' && ackNonce ? ackNonce : null;
            trackedNonces.clear();
            recoveredWithoutSnapshot = false;
            errorMsg = '';
          }
        } else if (action === 'explain') {
          explained = true;
          errorMsg = '';
        }
        save();
      } else if (ackStatus === 'limited') {
        refusedDuringPending = new Set();
        if (entry && typeof ackNonce === 'string' && ackNonce) {
          lastRecovered = {
            key: entry.action + ':' + JSON.stringify(entry.snapshot || null),
            nonce: ackNonce,
            action: entry.action,
            snapshot: entry.snapshot || null,
          };
          trackedNonces.set(ackNonce, { action: entry.action, snapshot: entry.snapshot || null });
        }
        errorMsg = 'Too many replies sent recently. Wait a moment and try again.';
        save();
      } else if (ackStatus === 'dismissed') {
        refusedDuringPending = new Set();
        if (lastRecovered && (!ackNonce || lastRecovered.nonce === ackNonce)) {
          lastRecovered = null;
        }
        recordDeliveredChatPortion();
        errorMsg = '';
        save();
      } else {
        refusedDuringPending = new Set();
        if (status !== 'open' && (!completedByNonce || ackNonce !== completedByNonce)) {
          // Ignore replayed historical failure from an obsolete submission once a
          // newer submission owns the current completed state.
          return true;
        }
        if (entry && typeof ackNonce === 'string' && ackNonce) {
          lastRecovered = {
            key: entry.action + ':' + JSON.stringify(entry.snapshot || null),
            nonce: ackNonce,
            action: entry.action,
            snapshot: entry.snapshot || null,
          };
          trackedNonces.set(ackNonce, { action: entry.action, snapshot: entry.snapshot || null });
        }
        if (status !== 'open') {
          if (entry && entry.snapshot) {
            answers = cloneAnswers(entry.snapshot.answers);
            note = entry.snapshot.note;
          }
          status = 'open';
          completedByNonce = null;
          autoResolvedFromSync = false;
          recoveredWithoutSnapshot = false;
        }
        recordDeliveredChatPortion();
        errorMsg = 'Could not send. Try again.';
        save();
      }
      render();
      return true;
    };

    const captureFocus = () => {
      const active = document.activeElement;
      if (!(active instanceof HTMLElement) || !container.contains(active)) return null;
      const token = active.getAttribute('data-rp-focus');
      if (!token) return null;
      const selection =
        active instanceof HTMLTextAreaElement
          ? { start: active.selectionStart, end: active.selectionEnd }
          : null;
      return { token, selection };
    };

    const restoreFocus = (saved) => {
      if (!saved) return;
      const all = container.querySelectorAll('[data-rp-focus]');
      for (const el of all) {
        if (el.getAttribute('data-rp-focus') === saved.token && el instanceof HTMLElement) {
          el.focus();
          if (saved.selection && el instanceof HTMLTextAreaElement) {
            try {
              el.setSelectionRange(saved.selection.start, saved.selection.end);
            } catch {}
          }
          return;
        }
      }
    };

    const render = () => {
      const savedFocus = captureFocus();
      container.replaceChildren();
      if (status === 'answered' || status === 'skipped') {
        const box = document.createElement('div');
        box.className = 'rp-question-answered';
        box.setAttribute('role', 'region');
        box.setAttribute('aria-label', status === 'skipped' ? 'Skipped decision' : 'Answered decision');

        const head = document.createElement('div');
        head.className = 'rp-question-heading';
        const label = document.createElement('span');
        label.textContent = status === 'skipped' ? 'Skipped' : 'Answered';
        head.appendChild(label);

        const editBtn = document.createElement('button');
        editBtn.type = 'button';
        editBtn.className = 'rp-question-edit';
        editBtn.setAttribute('data-rp-focus', 'edit');
        editBtn.textContent = status === 'skipped' ? 'Reopen' : 'Edit';
        editBtn.addEventListener('click', () => {
          status = 'open';
          completedByNonce = null;
          autoResolvedFromSync = false;
          preSyncDraft = null;
          preSyncQuestionDrafts = {};
          preSyncNote = null;
          syncedAnswerSnapshots = {};
          completedOutboxSnapshots = {};
          completedOutboxNoteSnapshot = null;
          recoveredWithoutSnapshot = false;
          errorMsg = '';
          save();
          render();
        });
        head.appendChild(editBtn);
        box.appendChild(head);

        if (status === 'answered' && recoveredWithoutSnapshot) {
          const noteEl = document.createElement('p');
          noteEl.className = 'rp-question-answered-q';
          noteEl.textContent =
            'Reply sent to thread (submitted selection details unavailable after recovery).';
          box.appendChild(noteEl);
        } else {
          for (const q of questions) {
            const row = document.createElement('div');
            row.className = 'rp-question-answered-row';
            const qp = document.createElement('p');
            qp.className = 'rp-question-answered-q';
            qp.textContent = q.question;
            row.appendChild(qp);
            const a = answers[q.id];
            const val =
              status === 'skipped' || a.skipped
                ? 'Skipped'
                : [...a.selected, a.text.trim()].filter(Boolean).join(' · ');
            if (val) {
              const vp = document.createElement('p');
              vp.className = 'rp-question-answered-v';
              vp.textContent = val;
              row.appendChild(vp);
            }
            box.appendChild(row);
          }
          if (status === 'answered' && note.trim()) {
            const noteRow = document.createElement('div');
            noteRow.className = 'rp-question-answered-row';
            const nl = document.createElement('p');
            nl.className = 'rp-question-answered-q';
            nl.textContent = noteLabelText;
            const nv = document.createElement('p');
            nv.className = 'rp-question-answered-v';
            nv.textContent = note.trim();
            noteRow.appendChild(nl);
            noteRow.appendChild(nv);
            box.appendChild(noteRow);
          }
        }
        container.appendChild(box);
        restoreFocus(savedFocus);
        return;
      }

      const card = document.createElement('div');
      card.className = 'rp-question-card';
      card.setAttribute('role', 'region');
      card.setAttribute('aria-label', 'Brief decision');

      const heading = document.createElement('p');
      heading.className = 'rp-question-heading';
      heading.textContent =
        typeof spec.heading === 'string' && spec.heading.trim()
          ? spec.heading.trim()
          : questions.length > 1
            ? 'Input needed · ' + questions.length + ' questions'
            : 'Input needed';
      card.appendChild(heading);

      // Use a plain container + explicit button click handler (not native form
      // submit) so Send works inside sandbox="allow-scripts" without allow-forms.
      const form = document.createElement('div');
      form.className = 'rp-question-body';
      form.addEventListener('keydown', (event) => {
        if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && !event.repeat) {
          event.preventDefault();
          triggerSend();
        }
      });

      const busy = pendingAction !== null;
      const off = repliesDisabled();

      for (const q of questions) {
        const a = answers[q.id];
        const fieldset = document.createElement('fieldset');
        if (busy) fieldset.disabled = true;

        const promptEl = document.createElement('p');
        promptEl.className = 'rp-question-prompt';
        promptEl.textContent = q.question;
        fieldset.appendChild(promptEl);

        if (q.options.length) {
          const hint = document.createElement('p');
          hint.className = 'rp-question-hint';
          hint.textContent = q.multiple ? 'Select all that apply' : 'Choose one';
          if (q.multiple && a.selected.length > 0) {
            const countSpan = document.createElement('span');
            countSpan.className = 'rp-question-hint-count';
            countSpan.textContent = ' · ' + a.selected.length + ' selected';
            hint.appendChild(countSpan);
          }
          fieldset.appendChild(hint);

          const list = document.createElement('div');
          list.className = 'rp-question-options';

          const selectOption = (opt, focusToken) => {
            const cur = answers[q.id];
            const has = cur.selected.includes(opt);
            const nextSel = has
              ? cur.selected.filter((v) => v !== opt)
              : q.multiple
                ? [...cur.selected, opt]
                : [opt];
            answers[q.id] = { ...cur, selected: nextSel, skipped: false };
            errorMsg = '';
            save();
            render();
            if (focusToken) restoreFocus({ token: focusToken, selection: null });
          };

          q.options.forEach((opt, idx) => {
            const checked = a.selected.includes(opt);
            const focusToken = 'opt:' + q.id + ':' + idx;
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'rp-question-option';
            btn.setAttribute('data-rp-focus', focusToken);
            btn.setAttribute('aria-pressed', checked ? 'true' : 'false');
            if (q.recommendation && opt === q.recommendation) {
              btn.setAttribute('data-recommended', 'true');
            }
            btn.appendChild(makeMark(q.multiple, checked));

            const span = document.createElement('span');
            span.className = 'rp-question-label';
            span.textContent = opt;
            btn.appendChild(span);

            if (q.recommendation && opt === q.recommendation) {
              const rec = document.createElement('span');
              rec.className = 'rp-question-recommended';
              rec.textContent = 'Recommended';
              btn.appendChild(rec);
            }

            const kbd = document.createElement('kbd');
            kbd.className = 'rp-question-key';
            kbd.textContent = LETTERS[idx] || String(idx + 1);
            btn.appendChild(kbd);

            btn.addEventListener('click', () => selectOption(opt, focusToken));
            list.appendChild(btn);
          });

          fieldset.addEventListener('keydown', (event) => {
            if (
              busy ||
              event.metaKey ||
              event.ctrlKey ||
              event.altKey ||
              event.repeat ||
              event.target instanceof HTMLTextAreaElement ||
              event.target instanceof HTMLInputElement
            )
              return;
            if (event.key.length === 1) {
              const idx = LETTERS.indexOf(event.key.toUpperCase());
              if (idx >= 0 && idx < q.options.length) {
                event.preventDefault();
                event.stopPropagation();
                selectOption(q.options[idx], 'opt:' + q.id + ':' + idx);
              }
            }
          });
          fieldset.appendChild(list);
        } else {
          const wrap = document.createElement('div');
          wrap.className = 'rp-question-free';
          const ta = document.createElement('textarea');
          ta.className = 'rp-question-textarea';
          ta.setAttribute('data-rp-focus', 'free:' + q.id);
          ta.rows = 1;
          ta.placeholder = q.placeholder;
          ta.value = a.text;
          ta.setAttribute('aria-label', q.question);
          ta.addEventListener('input', () => {
            answers[q.id] = { ...answers[q.id], text: ta.value, skipped: false };
            fitTextarea(ta);
            errorMsg = '';
            save();
            syncSendButton();
          });
          wrap.appendChild(ta);
          fieldset.appendChild(wrap);
        }

        if (questions.length > 1) {
          const skipToken = 'skip:' + q.id;
          const skipBtn = document.createElement('button');
          skipBtn.type = 'button';
          skipBtn.className = 'rp-question-skip';
          skipBtn.setAttribute('data-rp-focus', skipToken);
          skipBtn.setAttribute('aria-pressed', a.skipped ? 'true' : 'false');
          skipBtn.textContent = 'Skip this question';
          skipBtn.addEventListener('click', () => {
            const cur = answers[q.id];
            answers[q.id] = cur.skipped
              ? { selected: [], text: '', skipped: false }
              : { selected: [], text: '', skipped: true };
            errorMsg = '';
            save();
            render();
            restoreFocus({ token: skipToken, selection: null });
          });
          fieldset.appendChild(skipBtn);
        }

        form.appendChild(fieldset);
      }

      const noteSection = document.createElement('div');
      noteSection.className = 'rp-question-note';
      const noteId = 'rp-note-' + cardId.replace(/[^a-zA-Z0-9_-]/g, '_');
      const noteLabel = document.createElement('label');
      noteLabel.className = 'rp-question-note-label';
      noteLabel.setAttribute('for', noteId);
      noteLabel.textContent = noteLabelText;
      const noteArea = document.createElement('textarea');
      noteArea.id = noteId;
      noteArea.className = 'rp-question-textarea';
      noteArea.setAttribute('data-rp-focus', 'note');
      noteArea.rows = 1;
      noteArea.disabled = busy;
      noteArea.placeholder = notePlaceholder;
      noteArea.value = note;
      noteArea.addEventListener('input', () => {
        note = noteArea.value;
        fitTextarea(noteArea);
        errorMsg = '';
        save();
        syncSendButton();
      });
      noteSection.appendChild(noteLabel);
      noteSection.appendChild(noteArea);
      form.appendChild(noteSection);

      const errorEl = document.createElement('p');
      errorEl.className = 'rp-question-error';
      errorEl.setAttribute('role', 'alert');
      errorEl.hidden = !errorMsg;
      errorEl.textContent = errorMsg;
      form.appendChild(errorEl);

      const actions = document.createElement('div');
      actions.className = 'rp-question-actions';

      const sendBtn = document.createElement('button');
      sendBtn.type = 'button';
      sendBtn.className = 'rp-btn-primary';
      sendBtn.setAttribute('data-rp-focus', 'send');
      sendBtn.textContent = pendingAction === 'send' ? 'Sending…' : 'Send';
      sendBtn.addEventListener('click', triggerSend);
      const syncSendButton = () => {
        sendBtn.disabled = off || busy || !isComplete();
      };
      syncSendButton();

      const ignoreBtn = document.createElement('button');
      ignoreBtn.type = 'button';
      ignoreBtn.className = 'rp-btn-secondary';
      ignoreBtn.setAttribute('data-rp-focus', 'ignore');
      ignoreBtn.disabled = off || busy;
      ignoreBtn.title = 'Tell the thread you are skipping this';
      ignoreBtn.textContent = pendingAction === 'ignore' ? 'Sending…' : 'Ignore';
      ignoreBtn.addEventListener('click', triggerIgnore);

      const explainBtn = document.createElement('button');
      explainBtn.type = 'button';
      explainBtn.className = 'rp-btn-secondary';
      explainBtn.setAttribute('data-rp-focus', 'explain');
      explainBtn.disabled = off || busy || explained;
      explainBtn.title = 'Ask the thread for more context';
      explainBtn.textContent =
        pendingAction === 'explain' ? 'Asking…' : explained ? 'Asked' : 'Explain';
      explainBtn.addEventListener('click', triggerExplain);

      actions.appendChild(sendBtn);
      actions.appendChild(ignoreBtn);
      actions.appendChild(explainBtn);
      form.appendChild(actions);

      const keyHint = document.createElement('p');
      keyHint.className = 'rp-question-key-hint';
      keyHint.textContent = off
        ? 'Enable HTML preview replies in Settings to send from this brief.'
        : slowHint
          ? 'Waiting for confirmation from the owning thread…'
          : (isMac ? '⌘↵' : 'Ctrl+↵') + ' to send';
      form.appendChild(keyHint);

      card.appendChild(form);
      container.appendChild(card);
      fitTextarea(noteArea);
      restoreFocus(savedFocus);
    };

    const reconcileActiveNonces = (activeList) => {
      if (!pendingAction || !activeNonce) return;
      const activeSet = new Set(Array.isArray(activeList) ? activeList : []);
      if (activeSet.has(activeNonce)) return;
      const prev = trackedNonces.get(activeNonce);
      if (prev) {
        lastRecovered = {
          key: prev.action + ':' + JSON.stringify(prev.snapshot || null),
          nonce: activeNonce,
          action: prev.action,
          snapshot: prev.snapshot || null,
        };
      }
      pendingAction = null;
      activeNonce = null;
      clearSlowTimer();
      save();
      render();
    };

    const getSyncDescriptors = () =>
      questions.map((q) => ({
        cardId,
        q,
        appliedQid: appliedDecisionQids[q.id] || '',
        isSingleCard: questions.length === 1,
        cardNeedId,
        cardDecisionId,
        cardQuestionId,
      }));

    const applyMatchedDecisions = (matchedByQid) => {
      let changed = false;
      let learnedNewQid = false;
      let resolvedCount = 0;
      let newlyAppliedCount = 0;
      let allResolvedSkipped = true;
      let reopenedFromOptimistic = false;
      const hasPendingOrFailedNote =
        Boolean(pendingAction === 'send' && activeNonce && note.trim()) ||
        Boolean(
          lastRecovered &&
            lastRecovered.action === 'send' &&
            lastRecovered.snapshot &&
            typeof lastRecovered.snapshot.note === 'string' &&
            lastRecovered.snapshot.note.trim(),
        );
      const reopenedQids = new Set();
      for (const q of questions) {
        const hit = matchedByQid.get(q.id);
        latestMatchedState[q.id] = hit ? hit.state : null;
        if (!hit) continue;
        if (hit.state === 'withdrawn') {
          // Explicit agent withdrawal (resolve_need) or question replacement:
          // only invalidate when this card had previously applied an optimistic/
          // local answer for this decision; never falsely mark an unanswered card
          // Skipped and never infer withdrawal from absence (older peers / 100-row cap).
          const token = appliedDecisionTokens[q.id];
          const matchesApplied =
            typeof token === 'string' &&
            (token.startsWith(hit.needId + ':') ||
              (hit.replacesNeedId && token.startsWith(hit.replacesNeedId + ':')) ||
              (hit.questionId && appliedDecisionQids[q.id] === hit.questionId));
          if (matchesApplied) {
            delete appliedDecisionTokens[q.id];
            delete appliedDecisionQids[q.id];
            delete syncedAnswerSnapshots[q.id];
            delete completedOutboxSnapshots[q.id];
            reopenedFromOptimistic = true;
            reopenedQids.add(q.id);
            if (pendingAction !== null) refusedDuringPending.add(q.id);
            if (preSyncQuestionDrafts[q.id]) {
              answers[q.id] = cloneSingleAnswer(preSyncQuestionDrafts[q.id]);
              delete preSyncQuestionDrafts[q.id];
            } else if (preSyncDraft?.answers?.[q.id]) {
              answers[q.id] = cloneSingleAnswer(preSyncDraft.answers[q.id]);
            }
            if (questions.length === 1 && preSyncNote !== null) {
              note = preSyncNote;
              preSyncNote = null;
            } else if (questions.length === 1 && preSyncDraft) {
              note = preSyncDraft.note;
            }
            changed = true;
          }
          continue;
        }
        if (hit.state === 'open') {
          if (completedOutboxSnapshots[q.id]) {
            delete completedOutboxSnapshots[q.id];
            changed = true;
          }
          if (syncedAnswerSnapshots[q.id]) {
            delete syncedAnswerSnapshots[q.id];
            changed = true;
          }
          if (typeof appliedDecisionTokens[q.id] === 'string' && appliedDecisionTokens[q.id]) {
            const sameNeed = appliedDecisionTokens[q.id].startsWith(hit.needId + ':');
            delete appliedDecisionTokens[q.id];
            delete appliedDecisionQids[q.id];
            reopenedFromOptimistic = true;
            reopenedQids.add(q.id);
            if (sameNeed) {
              if (pendingAction !== null) refusedDuringPending.add(q.id);
              // Restore this question's pre-sync draft independently of whole-card
              // status so partially completed open cards never keep a refused answer
              // while preserving edits made to sibling questions.
              if (preSyncQuestionDrafts[q.id]) {
                answers[q.id] = cloneSingleAnswer(preSyncQuestionDrafts[q.id]);
                delete preSyncQuestionDrafts[q.id];
              } else if (preSyncDraft?.answers?.[q.id]) {
                answers[q.id] = cloneSingleAnswer(preSyncDraft.answers[q.id]);
              }
              if (questions.length === 1 && preSyncNote !== null) {
                note = preSyncNote;
                preSyncNote = null;
              } else if (questions.length === 1 && preSyncDraft) {
                note = preSyncDraft.note;
              }
            } else {
              // A newer open decision superseded the previously answered decision:
              // reset this question to a clean open state so the user can answer it.
              answers[q.id] = { selected: [], text: '', skipped: false };
              delete preSyncQuestionDrafts[q.id];
              if (questions.length === 1) {
                note = '';
                preSyncNote = null;
              }
            }
            changed = true;
          }
          continue;
        }
        resolvedCount += 1;
        if (hit.state !== 'skipped' && hit.state !== 'dismissed') {
          allResolvedSkipped = false;
        }
        const token = hit.needId + ':' + hit.state + ':' + JSON.stringify(hit.answer || null);
        if (appliedDecisionTokens[q.id] === token) continue;
        if (status === 'open' && !preSyncDraft) {
          preSyncDraft = { answers: cloneAnswers(answers), note };
        }
        if (!preSyncQuestionDrafts[q.id]) {
          preSyncQuestionDrafts[q.id] = cloneSingleAnswer(answers[q.id]);
        }
        if (questions.length === 1 && q.options.length > 0 && preSyncNote === null) {
          preSyncNote = note;
        }
        appliedDecisionTokens[q.id] = token;
        if (typeof hit.questionId === 'string' && hit.questionId) {
          if (appliedDecisionQids[q.id] !== hit.questionId) learnedNewQid = true;
          appliedDecisionQids[q.id] = hit.questionId;
        }
        refusedDuringPending.delete(q.id);
        newlyAppliedCount += 1;
        changed = true;
        if (hit.state === 'skipped' || hit.state === 'dismissed') {
          answers[q.id] = { selected: [], text: '', skipped: true };
          if (questions.length === 1 && !hasPendingOrFailedNote) note = '';
        } else {
          const rawAns = hit.answer && typeof hit.answer === 'object' ? hit.answer : {};
          const rawSel = Array.isArray(rawAns.selected)
            ? rawAns.selected.filter((v) => typeof v === 'string' && v.trim())
            : [];
          const mappedSel = [];
          const unmapped = [];
          for (const chosen of rawSel) {
            const mapped = q.options.length ? matchOptLabel(chosen, q.options) : null;
            if (mapped) {
              if (!mappedSel.includes(mapped)) mappedSel.push(mapped);
            } else {
              unmapped.push(chosen);
            }
          }
          let finalSel = mappedSel;
          if (!q.multiple && mappedSel.length > 1) {
            finalSel = [mappedSel[0]];
            unmapped.push(...mappedSel.slice(1));
          }
          const rawText = typeof rawAns.text === 'string' ? rawAns.text.trim() : '';
          if (questions.length === 1 && q.options.length > 0) {
            answers[q.id] = {
              selected: finalSel,
              text: unmapped.join(' · '),
              skipped: false,
            };
            note = rawText;
          } else {
            const combined = [...unmapped, rawText].filter(Boolean).join('\\n');
            answers[q.id] = {
              selected: finalSel,
              text: combined,
              skipped: false,
            };
          }
        }
        syncedAnswerSnapshots[q.id] = answerSignature(answers[q.id]);
      }
      if (reopenedFromOptimistic && (autoResolvedFromSync || status !== 'open')) {
        let hasUnmatchedBriefOnly = false;
        let reopenedHadNonSkipped = false;
        for (const q of questions) {
          if (reopenedQids.has(q.id)) {
            delete completedOutboxSnapshots[q.id];
            if (!answers[q.id].skipped) reopenedHadNonSkipped = true;
            continue;
          }
          const sibling = matchedByQid.get(q.id);
          if (sibling) {
            // Preserve sibling linked decisions that already succeeded so resend never
            // reclassifies them as unmatched chat replies (unless the user edits them).
            if (sibling.state !== 'open') {
              completedOutboxSnapshots[q.id] = answerSignature(answers[q.id]);
            }
          } else if (!autoResolvedFromSync && status !== 'open') {
            hasUnmatchedBriefOnly = true;
            completedOutboxSnapshots[q.id] =
              status === 'skipped' ? IGNORED_SIGNATURE : answerSignature(answers[q.id]);
          }
        }
        // When the earlier sent ack delivered the note via chat outbox (either
        // alongside brief-only questions or because all linked questions were
        // skipped), remember the delivered note so retrying the refused linked
        // decision does not resend the note unless the user edits it.
        if (
          !autoResolvedFromSync &&
          status !== 'open' &&
          note.trim() &&
          (hasUnmatchedBriefOnly || !reopenedHadNonSkipped)
        ) {
          completedOutboxNoteSnapshot = note.trim();
        }
        status = 'open';
        completedByNonce = null;
        autoResolvedFromSync = false;
        preSyncDraft = null;
        recoveredWithoutSnapshot = false;
        errorMsg = '';
      } else if (resolvedCount === questions.length && newlyAppliedCount > 0) {
        // While a brief submission is pending its host ack OR retains a failed
        // or recovered unsent note, keep the card open until that note's own
        // successful acknowledgement arrives. If the card was ALREADY closed by
        // a sent ack, preserve its acknowledged provenance (autoResolvedFromSync
        // stays false) so a later refusal still records delivered-note state.
        if (status === 'open' && !(pendingAction !== null && activeNonce) && !hasPendingOrFailedNote) {
          pendingAction = null;
          activeNonce = null;
          clearSlowTimer();
          recoveredWithoutSnapshot = false;
          errorMsg = '';
          autoResolvedFromSync = true;
          status = allResolvedSkipped ? 'skipped' : 'answered';
        }
      }
      if (changed) {
        save();
        render();
      }
      return learnedNewQid;
    };

    const initialSaved = getCardStore(cardId);
    if (Object.keys(initialSaved).length) {
      normalizeSaved(initialSaved);
    }

    const cardHandle = {
      id: cardId,
      questionCount: questions.length,
      hydrate: () => {
        if (dirty) return;
        const saved = getCardStore(cardId);
        if (Object.keys(saved).length) {
          normalizeSaved(saved);
          render();
        }
      },
      handleAck,
      reconcileActiveNonces,
      getSyncDescriptors,
      applyMatchedDecisions,
      setSelected: (qid, values) => {
        const q = questions.find((item) => item.id === qid);
        if (!q) return;
        const allowed = q.options.length ? new Set(q.options) : null;
        const clean = Array.isArray(values)
          ? values.filter((v) => typeof v === 'string' && (!allowed || allowed.has(v)))
          : [];
        answers[q.id] = {
          ...answers[q.id],
          selected: !q.multiple && clean.length > 1 ? [clean[0]] : clean,
          skipped: false,
        };
        save();
        render();
      },
      setNote: (text) => {
        note = typeof text === 'string' ? text : '';
        save();
        render();
      },
      getValues: () => ({ answers: cloneObj(answers), note, status, explained }),
    };

    cards.push(cardHandle);
    const existing = getCardStore(cardId);
    if (Object.keys(existing).length) normalizeSaved(existing);
    render();
    return cardHandle;
  };

  const applyRetiredSent = (next, action, snapshot, ackNonce) => {
    if (typeof ackNonce === 'string' && ackNonce) {
      const prevApplied = Array.isArray(next.appliedNonces)
        ? next.appliedNonces.filter((n) => typeof n === 'string' && n)
        : [];
      next.appliedNonces = [...prevApplied.filter((n) => n !== ackNonce), ackNonce].slice(-32);
    }
    if (action === 'send') {
      if (snapshot && snapshot.answers) {
        next.answers = snapshot.answers;
        next.note = typeof snapshot.note === 'string' ? snapshot.note : '';
      }
      next.status = 'answered';
    } else if (action === 'ignore') {
      next.status = 'skipped';
    } else if (action === 'explain') {
      next.explained = true;
    }
  };

  const reconcileRetiredAck = (ackStatus, ackNonce) => {
    if (typeof ackNonce !== 'string' || !ackNonce) return;
    const all = cloneObj(refreshBag()._rpQuestions);
    let changed = false;
    for (const [id, raw] of Object.entries(all)) {
      if (usedCardIds.has(id)) continue;
      const entry = cloneObj(raw);
      const next = { ...entry };
      let matched = false;
      if (entry.pending && typeof entry.pending === 'object' && entry.pending.nonce === ackNonce) {
        matched = true;
        delete next.pending;
        if (ackStatus === 'sent') {
          applyRetiredSent(next, entry.pending.action, entry.pending.snapshot, ackNonce);
          delete next.recovered;
        } else if (ackStatus === 'dismissed') {
          delete next.recovered;
        } else {
          next.recovered = {
            key: entry.pending.action + ':' + JSON.stringify(entry.pending.snapshot || null),
            nonce: ackNonce,
            action: entry.pending.action,
            snapshot: entry.pending.snapshot || null,
          };
        }
      }
      if (Array.isArray(entry.retryable)) {
        const hit = entry.retryable.find((r) => r && r.nonce === ackNonce);
        if (hit) {
          matched = true;
          const kept =
            ackStatus === 'sent' || ackStatus === 'dismissed' || ackStatus === 'limited'
              ? entry.retryable.filter((r) => !r || r.nonce !== ackNonce)
              : entry.retryable;
          if (kept.length) next.retryable = kept;
          else delete next.retryable;
          if (ackStatus === 'sent') {
            applyRetiredSent(next, hit.action, hit.snapshot, ackNonce);
            delete next.recovered;
          } else if (ackStatus === 'dismissed') {
            delete next.recovered;
          }
        }
      }
      if (
        entry.recovered &&
        typeof entry.recovered === 'object' &&
        entry.recovered.nonce === ackNonce &&
        (ackStatus === 'sent' || ackStatus === 'dismissed')
      ) {
        matched = true;
        if (ackStatus === 'sent') {
          applyRetiredSent(
            next,
            entry.recovered.action || 'send',
            entry.recovered.snapshot,
            ackNonce,
          );
        }
        delete next.recovered;
      }
      if (matched) {
        all[id] = next;
        changed = true;
      }
    }
    if (changed) {
      stateBag = { ...stateBag, _rpQuestions: all };
      persistBag();
    }
  };

  const reconcileRetiredSync = (activeList) => {
    const activeSet = new Set(Array.isArray(activeList) ? activeList : []);
    const all = cloneObj(refreshBag()._rpQuestions);
    let changed = false;
    for (const [id, raw] of Object.entries(all)) {
      if (usedCardIds.has(id)) continue;
      const entry = cloneObj(raw);
      const next = { ...entry };
      if (
        entry.pending &&
        typeof entry.pending === 'object' &&
        typeof entry.pending.nonce === 'string' &&
        !activeSet.has(entry.pending.nonce)
      ) {
        // Mirror active-card recovery: convert an inactive pending entry into a
        // durable recovered nonce instead of dropping its request identity.
        next.recovered = {
          key: entry.pending.action + ':' + JSON.stringify(entry.pending.snapshot || null),
          nonce: entry.pending.nonce,
          action: entry.pending.action,
          snapshot: entry.pending.snapshot || null,
        };
        delete next.pending;
        all[id] = next;
        changed = true;
      }
    }
    if (changed) {
      stateBag = { ...stateBag, _rpQuestions: all };
      persistBag();
    }
  };

  const syncAllCardsDecisions = (decisionList) => {
    if (!Array.isArray(decisionList)) return;
    lastSyncedDecisions = decisionList;
    const allSlots = [];
    for (const card of cards) {
      for (const desc of card.getSyncDescriptors()) {
        allSlots.push({ card, desc });
      }
    }
    if (!allSlots.length || !decisionList.length) return;
    const totalQs = allSlots.length;
    const claimed = new Set();
    const matchedSlot = new Map();
    const briefRefs = decisionList.filter((d) => d && d.referencesBrief === true);

    const tryUnique = (slotIdx, pool, pred) => {
      const hits = pool.filter((d) => d && !claimed.has(d.needId) && pred(d));
      if (hits.length !== 1) return false;
      claimed.add(hits[0].needId);
      matchedSlot.set(slotIdx, hits[0]);
      return true;
    };

    // Pass 1: Explicit IDs reserved across all cards first. Explicit targets
    // are binding: a question declaring decisionId/needId/questionId
    // never falls through to heuristically match a different decision.
    const explicitSlots = new Set();
    for (let i = 0; i < allSlots.length; i += 1) {
      const { q, isSingleCard, cardNeedId, cardDecisionId, cardQuestionId } = allSlots[i].desc;
      const explicitIds = [
        q.needId,
        q.decisionId,
        q.questionId,
        ...(isSingleCard ? [cardNeedId, cardDecisionId, cardQuestionId] : []),
      ].filter(Boolean);
      const qIdIsDecisionBinding = decisionList.some((d) => {
        if (!d) return false;
        const qIds = Array.isArray(d.questionIds) ? d.questionIds : [];
        return q.id === d.needId || (d.questionId && q.id === d.questionId) || qIds.includes(q.id);
      });
      if (explicitIds.length > 0 || qIdIsDecisionBinding) explicitSlots.add(i);
      tryUnique(i, decisionList, (d) => {
        const qIds = Array.isArray(d.questionIds) ? d.questionIds : [];
        for (const id of explicitIds) {
          if (id === d.needId || (d.questionId && id === d.questionId) || qIds.includes(id)) {
            return true;
          }
        }
        return q.id === d.needId || (d.questionId && q.id === d.questionId) || qIds.includes(q.id);
      });
    }

    const openBriefRefs = briefRefs.filter((d) => d.state === 'open');
    const resolvedBriefRefs = briefRefs.filter((d) => d.state !== 'open');

    // Pass 2: Brief-referencing exact/normalized question text matches. Active
    // open decisions take priority over historical resolved ones; among
    // historical resolutions of the same question text, the newest (first in
    // sorted order) wins. Reject ambiguous matches when multiple slots match
    // the same decision by text.
    const runTextPass = (pool, pickFirst) => {
      const textMatches = new Map();
      const textCounts = new Map();
      for (let i = 0; i < allSlots.length; i += 1) {
        if (matchedSlot.has(i) || explicitSlots.has(i)) continue;
        const q = allSlots[i].desc.q;
        const hits = pool.filter(
          (d) =>
            d &&
            !claimed.has(d.needId) &&
            (qTextsMatch(q.question, d.question) || qTextsMatch(q.question, d.title)),
        );
        const chosen = pickFirst ? hits[0] : hits.length === 1 ? hits[0] : null;
        if (chosen) {
          textMatches.set(i, chosen);
          textCounts.set(chosen.needId, (textCounts.get(chosen.needId) || 0) + 1);
        }
      }
      for (const [slotIdx, hit] of textMatches.entries()) {
        if (textCounts.get(hit.needId) === 1 && !claimed.has(hit.needId)) {
          claimed.add(hit.needId);
          matchedSlot.set(slotIdx, hit);
        }
      }
    };
    runTextPass(openBriefRefs, false);
    runTextPass(resolvedBriefRefs, true);

    // Pass 3: Strictly unambiguous brief-referencing option-list matches & 1:1
    // singleton, preferring active open candidates over historical resolutions.
    const runOptionPass = (pool) => {
      const optMatches = new Map();
      const optCounts = new Map();
      for (let i = 0; i < allSlots.length; i += 1) {
        if (matchedSlot.has(i) || explicitSlots.has(i)) continue;
        const q = allSlots[i].desc.q;
        const hits = pool.filter(
          (d) => d && !claimed.has(d.needId) && optListsMatch(q.options, d.options),
        );
        if (hits.length === 1) {
          optMatches.set(i, hits[0]);
          optCounts.set(hits[0].needId, (optCounts.get(hits[0].needId) || 0) + 1);
        }
      }
      for (const [slotIdx, hit] of optMatches.entries()) {
        if (optCounts.get(hit.needId) === 1 && !claimed.has(hit.needId)) {
          claimed.add(hit.needId);
          matchedSlot.set(slotIdx, hit);
        }
      }
    };
    runOptionPass(openBriefRefs);
    runOptionPass(resolvedBriefRefs);
    if (totalQs === 1 && !matchedSlot.has(0) && !explicitSlots.has(0)) {
      const remainingOpen = openBriefRefs.filter((d) => d && !claimed.has(d.needId));
      const remainingResolved = resolvedBriefRefs.filter((d) => d && !claimed.has(d.needId));
      if (remainingOpen.length === 1) {
        claimed.add(remainingOpen[0].needId);
        matchedSlot.set(0, remainingOpen[0]);
      } else if (remainingOpen.length === 0 && remainingResolved.length === 1) {
        claimed.add(remainingResolved[0].needId);
        matchedSlot.set(0, remainingResolved[0]);
      }
    }

    const withdrawnPool = decisionList.filter((d) => d && d.state === 'withdrawn');
    if (withdrawnPool.length > 0) {
      for (let i = 0; i < allSlots.length; i += 1) {
        if (matchedSlot.has(i)) continue;
        const appliedQid = allSlots[i].desc.appliedQid;
        if (!appliedQid) continue;
        tryUnique(i, withdrawnPool, (d) => Boolean(d.questionId && d.questionId === appliedQid));
      }
    }

    const byCard = new Map();
    for (const card of cards) byCard.set(card, new Map());
    for (const [slotIdx, hit] of matchedSlot.entries()) {
      const slot = allSlots[slotIdx];
      byCard.get(slot.card).set(slot.desc.q.id, hit);
    }
    let learnedAnyQid = false;
    for (const card of cards) {
      if (card.applyMatchedDecisions(byCard.get(card))) {
        learnedAnyQid = true;
      }
    }
    if (learnedAnyQid) registerCardBindings();
  };

  window.addEventListener('message', (event) => {
    if (event.source !== window.parent || !event.data || typeof event.data !== 'object') return;
    if (event.data.type === 'river-pilot.ack') {
      let handled = false;
      for (const card of cards) {
        if (card.handleAck(event.data.status, event.data.nonce, event.data)) {
          handled = true;
          break;
        }
      }
      if (!handled) reconcileRetiredAck(event.data.status, event.data.nonce);
      return;
    }
    if (event.data.type === 'river-pilot.ack.sync') {
      for (const card of cards) {
        card.reconcileActiveNonces(event.data.activeNonces);
      }
      reconcileRetiredSync(event.data.activeNonces);
      return;
    }
    if (event.data.type === 'river-pilot.decisions.sync') {
      syncAllCardsDecisions(event.data.decisions);
    }
  });

  const collectCardBindings = () => {
    const ids = new Set();
    for (const card of cards) {
      for (const desc of card.getSyncDescriptors()) {
        for (const id of [
          desc.cardNeedId,
          desc.cardDecisionId,
          desc.cardQuestionId,
          desc.appliedQid,
          desc.q.id,
          desc.q.needId,
          desc.q.decisionId,
          desc.q.questionId,
        ]) {
          if (id && ids.size < 128) ids.add(id);
        }
      }
    }
    return [...ids];
  };

  const collectCardDescriptors = () => {
    const out = [];
    for (const card of cards) {
      if (out.length >= 32) break;
      const descs = card.getSyncDescriptors();
      if (!descs.length) continue;
      const first = descs[0];
      out.push({
        cardId: first.cardId,
        ...(first.cardDecisionId ? { decisionId: first.cardDecisionId } : {}),
        ...(first.cardNeedId ? { needId: first.cardNeedId } : {}),
        ...(first.cardQuestionId ? { questionId: first.cardQuestionId } : {}),
        questions: descs.slice(0, 32).map((d) => ({
          id: d.q.id,
          question: String(d.q.question || ''),
          options: Array.isArray(d.q.options) ? d.q.options.slice(0, 32) : [],
          ...(d.q.needId ? { needId: d.q.needId } : {}),
          ...(d.q.decisionId ? { decisionId: d.q.decisionId } : {}),
          ...(d.q.questionId ? { questionId: d.q.questionId } : {}),
        })),
      });
    }
    return out;
  };

  let booted = false;
  const registerCardBindings = () => {
    try {
      const bindings = collectCardBindings();
      const descriptors = collectCardDescriptors();
      if (bindings.length || descriptors.length) {
        window.parent.postMessage(
          {
            type: 'river-pilot.decisions.register',
            ...(bindings.length ? { bindings } : {}),
            ...(descriptors.length ? { cards: descriptors } : {}),
          },
          '*',
        );
      }
    } catch {}
  };
  const requestAckSync = () => {
    try {
      registerCardBindings();
      window.parent.postMessage({ type: 'river-pilot.ack.sync.request' }, '*');
    } catch {}
  };

  const boot = () => {
    booted = true;
    const nodes = document.querySelectorAll('[data-rp-questions]');
    nodes.forEach((el, idx) => {
      if (el.getAttribute('data-rp-mounted') === 'true') return;
      const script = el.querySelector('script[type="application/json"]');
      if (!script || !script.textContent) return;
      try {
        const spec = JSON.parse(script.textContent);
        el.setAttribute('data-rp-mounted', 'true');
        mountQuestions(el, spec, idx);
      } catch {}
    });
    // Always request ack/outbox reconciliation on boot when any card is mounted
    // (or any retired card has unresolved recovery) so a crash during the 50 ms
    // localStorage shim flush window still restores Answered/Skipped/Asked state.
    const allCards = cloneObj(stateBag._rpQuestions);
    if (
      cards.length > 0 ||
      Object.values(allCards).some((entry) => hasUnresolvedRecovery(entry))
    ) {
      requestAckSync();
    }
  };

  window.RiverPilotBrief = {
    mountQuestions: (el, spec) => {
      const handle = mountQuestions(el, spec, cards.length);
      if (handle && lastSyncedDecisions) {
        syncAllCardsDecisions(lastSyncedDecisions);
      }
      if (handle && booted) requestAckSync();
      return handle;
    },
    getState: () => readStorageObj(AUTHOR_STATE_KEY),
    setState: (patch) => {
      if (!patch || typeof patch !== 'object' || Array.isArray(patch)) return;
      const merged = { ...readStorageObj(AUTHOR_STATE_KEY), ...patch };
      writeStorageObj(AUTHOR_STATE_KEY, merged);
    },
    onStateRestore: (fn) => {
      if (typeof fn !== 'function') return;
      restoreListeners.push(fn);
      const current = readStorageObj(AUTHOR_STATE_KEY);
      if (Object.keys(current).length) {
        try {
          fn(current);
        } catch {}
      }
    },
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot, { once: true });
  } else {
    boot();
  }
})();`;

/**
 * Elements removed unconditionally during best-effort sanitization.
 * Keeps inline `<script>` for interactive brief controls (inside the
 * opaque-origin zero-network sandbox) while stripping external script tags,
 * `noscript` / declarative shadow DOM templates, embedded frames/plugins,
 * `<base>`, and refresh/CSP meta overrides.
 */
const BLOCKED_ELEMENTS =
  'noscript, template[shadowrootmode], iframe, frame, frameset, object, embed, applet, base, meta[http-equiv="refresh" i], meta[http-equiv="content-security-policy" i]';

/** URL-bearing attributes checked for active script schemes. */
const URL_ATTRS = new Set([
  'href',
  'xlink:href',
  'src',
  'action',
  'formaction',
  'poster',
  'background',
  'data',
  'cite',
]);

function isDangerousUrl(value: string): boolean {
  // Strip ASCII whitespace and C0 control characters before inspecting scheme
  // so obfuscated `java\tscript:` or `  javascript:` URLs are caught.
  let normalized = '';
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x20 || code === 0x7f) continue;
    normalized += value[i];
  }
  const lower = normalized.toLowerCase();
  return (
    lower.startsWith('javascript:') ||
    lower.startsWith('vbscript:') ||
    lower.startsWith('data:text/html') ||
    lower.startsWith('data:application/')
  );
}

function isRemoteUrl(value: string): boolean {
  const trimmed = value.trim().toLowerCase();
  return trimmed.startsWith('http:') || trimmed.startsWith('https:') || trimmed.startsWith('//');
}

/**
 * Prepares an HTML brief for themed interactive inline rendering.
 *
 * Security boundary: the response `Content-Security-Policy`
 * (`default-src 'none'; script-src 'unsafe-inline'; img-src data: blob:; ...; sandbox allow-scripts`),
 * the opaque-origin `river-pilot-page:` sandbox (never `allow-same-origin`),
 * `allow_main_navigation`, and the isolated-world `GestureGate` form the real
 * isolation boundary. The DOM cleanup here is defense-in-depth before
 * serialization:
 * - Parses inertly via `DOMParser` (never executes scripts or fetches resources).
 * - Strips external `<script src|href>`, `<noscript>`, declarative shadow DOM
 *   `<template shadowrootmode>`, embedded frames/plugins, `<base>`, external
 *   `<link>`, refresh/CSP `<meta>` tags, `srcdoc`/`ping`, and `javascript:` /
 *   `vbscript:` / `data:text/html` URLs while preserving inline `<script>` for
 *   client-side interactivity, `pageState`, and `river-pilot.reply`.
 * - Syncs `<html data-theme="light|dark">` to River Pilot's active theme.
 * - Prepends `<meta http-equiv="Content-Security-Policy">` and the `go/notes`
 *   fallback base stylesheet before any author `<style>` blocks.
 */
export function prepareBriefHtml(
  rawHtml: string,
  theme: BriefTheme,
  options: { replies?: boolean; storage?: boolean } = {},
): string {
  const doc = new DOMParser().parseFromString(rawHtml, 'text/html');

  for (const node of [...doc.querySelectorAll(BLOCKED_ELEMENTS)]) {
    node.remove();
  }

  // Allow inline `<script>` for interactive controls, but strip any external
  // script reference (`src`, SVG `href` / `xlink:href`).
  for (const script of [...doc.querySelectorAll('script')]) {
    if (
      script.hasAttribute('src') ||
      script.hasAttribute('href') ||
      script.hasAttribute('xlink:href')
    ) {
      script.remove();
    }
  }

  // Strip external stylesheet / preload / remote `<link>` tags; allow only
  // self-contained `data:` icons.
  for (const link of [...doc.querySelectorAll('link')]) {
    const rel = (link.getAttribute('rel') ?? '').trim().toLowerCase();
    const href = (link.getAttribute('href') ?? '').trim().toLowerCase();
    const isDataIcon = rel === 'icon' && href.startsWith('data:image/');
    if (!isDataIcon) link.remove();
  }

  for (const element of doc.querySelectorAll('*')) {
    const tag = element.localName.toLowerCase();
    for (const attr of [...element.attributes]) {
      const name = attr.name.toLowerCase();
      if (name === 'srcdoc' || name === 'ping') {
        element.removeAttribute(attr.name);
        continue;
      }
      if (URL_ATTRS.has(name)) {
        if (isDangerousUrl(attr.value)) {
          element.removeAttribute(attr.name);
          continue;
        }
        // Block remote SVG `<use>` / `<image>` references while keeping `#id`
        // fragment references and `data:` URIs intact.
        if ((tag === 'use' || tag === 'image') && isRemoteUrl(attr.value)) {
          element.removeAttribute(attr.name);
        }
      }
    }
  }

  doc.documentElement.setAttribute('data-theme', theme);
  if (options.replies !== undefined) {
    doc.documentElement.setAttribute('data-rp-replies', options.replies ? 'on' : 'off');
  }

  let head = doc.head;
  if (!head) {
    head = doc.createElement('head');
    doc.documentElement.prepend(head);
  }

  const baseStyle = doc.createElement('style');
  baseStyle.setAttribute('data-river-pilot-brief-base', 'true');
  baseStyle.textContent = BRIEF_BASE_STYLES;

  const hasCharset = Boolean(head.querySelector('meta[charset]'));
  head.prepend(baseStyle);
  // Only inject the static `<meta>` CSP when native per-session storage is off;
  // persisted briefs served through `page_preview.rs` enforce an exact per-session
  // HTTP `Content-Security-Policy` header permitting `connect-src <origin>/__riverPilot_state__`.
  if (!options.storage) {
    const cspMeta = doc.createElement('meta');
    cspMeta.setAttribute('http-equiv', 'Content-Security-Policy');
    cspMeta.setAttribute('content', BRIEF_HTML_CSP);
    head.prepend(cspMeta);
  }
  if (!hasCharset) {
    const charsetMeta = doc.createElement('meta');
    charsetMeta.setAttribute('charset', 'utf-8');
    head.prepend(charsetMeta);
  }

  // Inject the built-in RiverPilotBrief inline decision-card runtime BEFORE any
  // author `<script>` in `<head>` or `<body>`, and only when the brief declares
  // `[data-rp-questions]` or references `RiverPilotBrief`, keeping static briefs
  // free of extra script overhead.
  const needsQuestionsRuntime =
    Boolean(doc.querySelector('[data-rp-questions]')) ||
    [...doc.querySelectorAll('script')].some((script) =>
      (script.textContent ?? '').includes('RiverPilotBrief'),
    );
  if (needsQuestionsRuntime) {
    const runtimeScript = doc.createElement('script');
    runtimeScript.setAttribute('data-river-pilot-brief-ui', 'true');
    runtimeScript.textContent = BRIEF_QUESTIONS_RUNTIME;
    baseStyle.after(runtimeScript);
  }

  return `<!DOCTYPE html>\n${doc.documentElement.outerHTML}`;
}
