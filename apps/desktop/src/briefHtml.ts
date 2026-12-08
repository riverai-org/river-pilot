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
 * Strict Content-Security-Policy applied to rendered HTML briefs (both via
 * HTTP response header in `page_preview.rs` and as a `<meta>` fallback).
 * Omits `script-src` so `default-src 'none'` blocks all script execution and
 * external network fetches while permitting inline styles and `data:`/`blob:`
 * images.
 */
export const BRIEF_HTML_CSP =
  "default-src 'none'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; form-action 'none'; base-uri 'none'; frame-src 'none';";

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

function htmlToMarkdownFallback(rawHtml: string, title: string, summary: string): string {
  const doc = new DOMParser().parseFromString(rawHtml, 'text/html');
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
details > summary { cursor: pointer; }
table { border-collapse: collapse; }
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
}
`.trim();

/**
 * Elements removed unconditionally during best-effort sanitization.
 * Includes `noscript` and `template` to prevent scripting-off/on parser
 * differentials and declarative shadow DOM bypasses.
 */
const BLOCKED_ELEMENTS =
  'script, noscript, template, iframe, frame, frameset, object, embed, applet, base, meta[http-equiv="refresh" i], meta[http-equiv="content-security-policy" i]';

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
 * Prepares an HTML brief for themed inline rendering.
 *
 * Security boundary: the response `Content-Security-Policy` (`default-src 'none'`
 * without `script-src`), the opaque-origin `river-pilot-page:` sandbox (never
 * `allow-same-origin`), and `allow_main_navigation` form the real isolation
 * boundary. The DOM cleanup here is defense-in-depth so malformed or hostile
 * markup is stripped before serialization:
 * - Parses inertly via `DOMParser` (never executes scripts or fetches resources).
 * - Strips `<script>`, `<noscript>`, `<template>`, embedded frames/plugins,
 *   `<base>`, external `<link>`, refresh/CSP `<meta>` tags, inline `on*` event
 *   handlers, and `javascript:` / `vbscript:` / `data:text/html` URLs.
 * - Syncs `<html data-theme="light|dark">` to River Pilot's active theme.
 * - Prepends `<meta http-equiv="Content-Security-Policy">` and the `go/notes`
 *   fallback base stylesheet before any author `<style>` blocks.
 */
export function prepareBriefHtml(rawHtml: string, theme: BriefTheme): string {
  const doc = new DOMParser().parseFromString(rawHtml, 'text/html');

  for (const node of [...doc.querySelectorAll(BLOCKED_ELEMENTS)]) {
    node.remove();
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
      if (name.startsWith('on') || name === 'srcdoc' || name === 'ping') {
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

  let head = doc.head;
  if (!head) {
    head = doc.createElement('head');
    doc.documentElement.prepend(head);
  }

  const baseStyle = doc.createElement('style');
  baseStyle.setAttribute('data-river-pilot-brief-base', 'true');
  baseStyle.textContent = BRIEF_BASE_STYLES;

  const cspMeta = doc.createElement('meta');
  cspMeta.setAttribute('http-equiv', 'Content-Security-Policy');
  cspMeta.setAttribute('content', BRIEF_HTML_CSP);

  const hasCharset = Boolean(head.querySelector('meta[charset]'));
  head.prepend(baseStyle);
  head.prepend(cspMeta);
  if (!hasCharset) {
    const charsetMeta = doc.createElement('meta');
    charsetMeta.setAttribute('charset', 'utf-8');
    head.prepend(charsetMeta);
  }

  return `<!DOCTYPE html>\n${doc.documentElement.outerHTML}`;
}
