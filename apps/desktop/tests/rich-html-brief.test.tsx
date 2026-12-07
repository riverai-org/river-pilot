// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import { act as action, backend, workflow } from '../src/api';
import { resetBriefStateForTest } from '../src/briefState';
import { DaemonCapabilities, OpenThread, ThreadTitles } from '../src/hooks';
import type { EditorCommands } from '../src/editorCommands';
import { PlanPane } from '../src/PlanPane';
import { createNavigation, NavigationContext } from '../src/navigation';
import { deliverPagePreview } from '../src/pagePreview';
import { patchBriefSummary, rememberSavedPlan } from '../src/planStore';
import { RecordPane } from '../src/RecordPane';
import {
  BRIEF_HTML_CSP,
  briefMarkdownFallback,
  isHtmlBrief,
  prepareBriefHtml,
  RICH_HTML_BRIEFS_CAPABILITY,
} from '../src/briefHtml';
import { Settings } from '../src/Settings';
import { defaultConfig, type Artifact, type Thread, type Warp } from '../src/types';
import type { Updates } from '../src/UpdateControls';

import { parseMarkdownTree } from '../src/markdownTree';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/markdownParser', () => ({
  cachedDocumentMarkdown: (text: string) => parseMarkdownTree(text),
  parseDocumentMarkdown: async (text: string) => parseMarkdownTree(text),
}));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/PhoneSettings', () => ({ PhoneSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));
vi.mock('../src/PlanEditor', () => ({
  default: ({
    initialValue,
    label,
    onChange,
  }: {
    initialValue: string;
    label?: string;
    onChange(text: string): void;
  }) => (
    <textarea
      aria-label={label ?? 'Brief source'}
      defaultValue={initialValue}
      onChange={(event) => onChange(event.target.value)}
    />
  ),
}));
vi.mock('../src/api', () => ({
  workflow: vi.fn(() => new Promise(() => {})),
  act: vi.fn(async () => undefined),
  backend: vi.fn(async () => ({ models: [], errors: [], sounds: [] })),
  isLinkError: () => false,
}));

const warp: Warp = { id: 'w1', name: 'Storage', color: 2 } as Warp;
const owner: Thread = {
  id: 'owner-thread',
  title: 'Brief Author',
  cwd: '/repo',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: 'w1',
};

const SAMPLE_HTML_BRIEF = `<!DOCTYPE html>
<html lang="en" data-theme="light">
<head>
  <title>Architecture Brief</title>
  <style>
    .sheet > header { border-bottom: 1px solid var(--border); }
    .kpi { background: var(--surface); color: var(--ink); }
  </style>
</head>
<body>
  <main class="sheet">
    <header><h1 id="summary">System Overview</h1></header>
    <svg viewBox="0 0 200 60" preserveAspectRatio="xMidYMid meet">
      <rect x="4" y="4" width="80" height="40" rx="6" fill="var(--surface-subtle)" />
      <text x="16" y="28">Ingest</text>
    </svg>
    <details open>
      <summary>Evidence</summary>
      <p><a href="#summary">Back to top</a></p>
      <p><a href="thread:other-thread">Related thread</a></p>
      <p><a href="brief:11111111-1111-1111-1111-111111111111">Linked brief</a></p>
      <p><a href="plan:22222222-2222-2222-2222-222222222222">Linked plan</a></p>
      <p><a href="src/main.rs#L12">Source file</a></p>
      <p><a href="https://example.com/report">External report</a></p>
    </details>
  </main>
</body>
</html>`;

const htmlBrief: Artifact = {
  id: 'html-brief-1',
  threadId: owner.id,
  kind: 'brief',
  title: 'Architecture Brief',
  summary: 'End-to-end storage overview with inline diagram',
  text: SAMPLE_HTML_BRIEF,
  revision: 1,
  at: '2026-12-04T18:05:00Z',
  unread: false,
  archived: false,
};

const markdownBrief: Artifact = {
  id: 'md-brief-1',
  threadId: owner.id,
  kind: 'brief',
  title: 'Markdown Status',
  summary: 'Plain Markdown brief with a fenced HTML snippet',
  text: '# Markdown Status\n\n```html\n<!DOCTYPE html><html><body>code sample</body></html>\n```',
  revision: 1,
  at: '2026-12-04T17:05:00Z',
  unread: false,
  archived: false,
};

const linkedBrief: Artifact = {
  id: '11111111-1111-1111-1111-111111111111',
  threadId: owner.id,
  kind: 'brief',
  title: 'Linked Brief',
  summary: 'Target brief',
  text: '# Linked Brief',
  revision: 1,
  at: '2026-12-04T16:05:00Z',
  unread: false,
  archived: false,
};

const linkedPlan: Artifact = {
  id: '22222222-2222-2222-2222-222222222222',
  threadId: owner.id,
  kind: 'plan',
  title: 'Linked Plan',
  summary: 'Target plan',
  text: '# Linked Plan',
  revision: 1,
  at: '2026-12-04T15:05:00Z',
  unread: false,
  archived: false,
};

const updates: Updates = {
  status: null,
  open: false,
  setOpen: vi.fn(),
  dismiss: vi.fn(),
  saving: false,
  phase: 'idle',
  progress: null,
  busy: false,
  changingChannel: false,
  checking: false,
  checked: false,
  error: '',
  check: vi.fn(),
  setChannel: vi.fn(),
  install: vi.fn(),
  checksEnded: 0,
  failure: { shown: null, dismiss: vi.fn() },
  goingBack: null,
  goBack: vi.fn(),
  cancelGoBack: vi.fn(),
  restart: {
    sequence: null,
    failure: null,
    start: vi.fn(),
    cancel: vi.fn(),
    clearFailure: vi.fn(),
  },
};

let container: HTMLDivElement;
let root: Root;
let nextSession = 1;
const openedSessions: Array<{
  session: string;
  html: string;
  cwd: string | null;
  host: string | null;
  allowScripts?: boolean;
}> = [];
const closedSessions: string[] = [];

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  Element.prototype.scrollIntoView = vi.fn();
  localStorage.clear();
  resetBriefStateForTest();
  document.documentElement.dataset.theme = 'light';
  nextSession = 1;
  openedSessions.length = 0;
  closedSessions.length = 0;

  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      const { html, cwd, host, allowScripts } = args as {
        html: string;
        cwd: string | null;
        host: string | null;
        allowScripts?: boolean;
      };
      const session = `brief-sess-${nextSession++}`;
      openedSessions.push({ session, html, cwd, host, allowScripts });
      return {
        session,
        url: `river-pilot-page://${session}/__riverPilot_index__.html`,
        sha256: 'deadbeef',
      };
    }
    if (command === 'page_preview_close') {
      closedSessions.push((args as { session: string }).session);
      return undefined;
    }
    return undefined;
  });

  vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
    const id = (input as { id?: string } | undefined)?.id;
    if (operation === 'plan') {
      const found = [htmlBrief, markdownBrief, linkedBrief, linkedPlan].find((a) => a.id === id);
      if (found) return Promise.resolve({ ...found });
    }
    if (operation === 'plans') {
      return Promise.resolve({
        plans: [htmlBrief, markdownBrief, linkedBrief, linkedPlan].map((b) => ({
          id: b.id,
          threadId: b.threadId,
          kind: b.kind,
          title: b.title,
          summary: b.summary,
          revision: b.revision,
          at: b.at,
          unread: b.unread,
          archived: b.archived,
        })),
      });
    }
    if (operation === 'set_brief_state') return Promise.resolve({});
    return new Promise(() => {});
  });

  patchBriefSummary(htmlBrief.id, { unread: false, archived: false });
  patchBriefSummary(markdownBrief.id, { unread: false, archived: false });
  rememberSavedPlan(linkedBrief);
  rememberSavedPlan(linkedPlan);

  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.mocked(openUrl).mockClear();
  vi.mocked(invoke).mockClear();
  vi.mocked(action).mockClear();
  vi.mocked(backend).mockClear();
  vi.unstubAllGlobals();
});

describe('isHtmlBrief detection', () => {
  it('classifies self-contained HTML documents as HTML and keeps Markdown with HTML/fences as Markdown', () => {
    for (const html of [
      SAMPLE_HTML_BRIEF,
      '  \n<!doctype html><html><body>ok</body></html>',
      '\uFEFF<!DOCTYPE html><html><body>ok</body></html>',
      '<!-- generated -->\n<!DOCTYPE html><html><body>ok</body></html>',
      '<html lang="en"><body>hi</body></html>',
      '<head><style>body{}</style></head><body>hi</body>',
      '<body><h1>Report</h1></body>',
      '<style>:root{--bg:#fff}</style>\n<main><h1>Fragment</h1></main>',
    ]) {
      expect(isHtmlBrief(html), html).toBe(true);
    }

    for (const md of [
      '',
      '   ',
      '# Title\n\nBody text.',
      '```html\n<!DOCTYPE html><html><body>fence</body></html>\n```',
      '# Doc\n\n```html\n<!DOCTYPE html><html></html>\n```',
      'HTML documents begin with `<!DOCTYPE html>`.',
      '<details><summary>Click</summary>\n\n- item\n</details>',
      '<div align="center">\n\n# Centered\n\n</div>',
      '<table><tr><th>A</th></tr></table>',
      '<img src="chart.png" alt="c">\n\n# Heading',
      '<!-- note -->\n# Heading',
      '<html-widget>custom</html-widget>',
      '<style>body{}</style>\n# Heading',
    ]) {
      expect(isHtmlBrief(md), md).toBe(false);
    }
  });
});

describe('prepareBriefHtml sanitization, CSP, and theme injection', () => {
  it('neutralizes scripts, event handlers, dangerous URLs, and external embeds while preserving SVG, styles, and safe links', () => {
    const hostile = `<!DOCTYPE html>
<html data-theme="light">
<head>
  <link rel="stylesheet" href="https://evil.example/a.css">
  <link rel="icon" href="data:image/svg+xml,<svg/>">
  <base href="https://evil.example/">
  <meta http-equiv="refresh" content="0;url=https://evil.example/">
  <meta http-equiv="Content-Security-Policy" content="default-src * 'unsafe-inline'">
  <style>.sheet > h1 { color: var(--green); }</style>
</head>
<body onload="window.__TAURI__.core.invoke('boom')">
  <script>alert('xss')</script>
  <main class="sheet">
    <h1 onclick="alert(1)">Safe Title</h1>
    <svg viewBox="0 0 100 50" onload="alert(2)">
      <script>alert('svg-xss')</script>
      <use href="https://evil.example/sprite.svg#x"></use>
      <rect x="0" y="0" width="100" height="50" />
    </svg>
    <a id="js-link" href="  JaVa\tScRiPt:alert(3)">Bad</a>
    <a id="data-html" href="data:text/html,<script>alert(4)</script>">Bad data</a>
    <a id="brief-link" href="brief:linked-brief">Good brief</a>
    <a id="anchor-link" href="#section-1">Anchor</a>
    <iframe src="https://evil.example/frame"></iframe>
    <object data="https://evil.example/obj"></object>
    <embed src="https://evil.example/emb">
    <img src="data:image/png;base64,iVBORw0KGgo=" onerror="alert(5)">
    <noscript><p title="</noscript><meta http-equiv='refresh' content='0;url=https://evil.example'>"></p></noscript>
    <template shadowrootmode="open"><script>alert('shadow')</script></template>
    <details open><summary>Details</summary><p>Visible</p></details>
  </main>
</body>
</html>`;

    const prepared = prepareBriefHtml(hostile, 'dark');
    const parsed = new DOMParser().parseFromString(prepared, 'text/html');

    // Theme synced to active mode.
    expect(parsed.documentElement.getAttribute('data-theme')).toBe('dark');

    // Strict CSP injected, hostile CSP & refresh removed.
    const cspMetas = [...parsed.querySelectorAll('meta[http-equiv="Content-Security-Policy"]')];
    expect(cspMetas).toHaveLength(1);
    expect(cspMetas[0].getAttribute('content')).toBe(BRIEF_HTML_CSP);
    expect(BRIEF_HTML_CSP).toContain("default-src 'none'");
    expect(BRIEF_HTML_CSP).toContain("style-src 'unsafe-inline'");
    expect(BRIEF_HTML_CSP).toContain('img-src data: blob:');
    expect(BRIEF_HTML_CSP).not.toContain('script-src');
    expect(parsed.querySelector('meta[http-equiv="refresh"]')).toBeNull();

    // Base fallback tokens prepended before author style so author styles win cascade.
    const styles = [...parsed.head.querySelectorAll('style')];
    expect(styles.length).toBeGreaterThanOrEqual(2);
    expect(styles[0].getAttribute('data-river-pilot-brief-base')).toBe('true');
    expect(styles[0].textContent).toContain(':root[data-theme="dark"]');
    expect(styles[0].textContent).toContain('--surface-subtle');
    expect(styles[0].textContent).toContain('--green');
    expect(styles[1].textContent).toContain('.sheet > h1');

    // Active payloads & external embeds stripped (including noscript/template parser traps).
    expect(parsed.querySelectorAll('script, noscript, template')).toHaveLength(0);
    expect(prepared).not.toContain('evil.example');
    expect(parsed.querySelectorAll('iframe, object, embed, base')).toHaveLength(0);
    expect(parsed.querySelectorAll('link[rel="stylesheet"]')).toHaveLength(0);
    expect(parsed.querySelectorAll('link[rel="icon"]')).toHaveLength(1);
    expect(parsed.body.hasAttribute('onload')).toBe(false);
    expect(parsed.querySelector('h1')?.hasAttribute('onclick')).toBe(false);
    expect(parsed.querySelector('svg')?.hasAttribute('onload')).toBe(false);
    expect(parsed.querySelector('img')?.hasAttribute('onerror')).toBe(false);
    expect(parsed.querySelector('#js-link')?.hasAttribute('href')).toBe(false);
    expect(parsed.querySelector('#data-html')?.hasAttribute('href')).toBe(false);
    expect(parsed.querySelector('use')?.hasAttribute('href')).toBe(false);

    // Safe SVG, details, data image, and safe links preserved.
    expect(parsed.querySelector('svg')?.getAttribute('viewBox')).toBe('0 0 100 50');
    expect(parsed.querySelector('#brief-link')?.getAttribute('href')).toBe('brief:linked-brief');
    expect(parsed.querySelector('#anchor-link')?.getAttribute('href')).toBe('#section-1');
    expect(parsed.querySelector('img')?.getAttribute('src')).toContain('data:image/png');
    expect(parsed.querySelector('details')?.hasAttribute('open')).toBe(true);
  });

  it('preserves indentation inside preformatted code blocks and balances parenthesized links when extracting Markdown fallback', () => {
    const codeHtml =
      '<!DOCTYPE html><html><head><style>.chevron::before { content: "<"; }</style></head><body><h1>Snippet</h1><p><a href="app/(main)/page.tsx">Page</a></p><pre><code>def run(ready):\n    if ready:\n        return 1\n</code></pre><pre>  first: 1\n  second: 2</pre></body></html>';
    const md = briefMarkdownFallback({
      title: 'Snippet',
      summary: 'Code example',
      text: codeHtml,
    });
    expect(md).toContain('def run(ready):\n    if ready:\n        return 1');
    expect(md).toContain('```\n  first: 1\n  second: 2\n```');
    expect(md).toContain('[Page](app/%28main%29/page.tsx)');

    // Embedded triple backticks inside `<pre>` use a 4-backtick outer fence so
    // indentation and subsequent prose/links render outside the code block.
    const nestedFenceHtml =
      '<!DOCTYPE html><html><body><pre>```yaml\n  a: 1\n  b: 2\n```</pre><p>After <a href="https://example.com/ok">Citation</a></p></body></html>';
    const nestedMd = briefMarkdownFallback({
      title: 'Nested',
      summary: 'Summary',
      text: nestedFenceHtml,
    });
    expect(nestedMd).toContain('````\n```yaml\n  a: 1\n  b: 2\n```\n````');
    const nestedTree = parseMarkdownTree(nestedMd);
    const preEl = nestedTree.children.find(
      (node) => node.type === 'element' && node.tagName === 'pre',
    );
    const pEl = nestedTree.children.find((node) => node.type === 'element' && node.tagName === 'p');
    expect(JSON.stringify(preEl)).toContain('  a: 1\\n  b: 2');
    expect(JSON.stringify(pEl)).toContain('https://example.com/ok');

    const preLinkMd = briefMarkdownFallback({
      title: 'PreLink',
      summary: 'Summary',
      text: '<!DOCTYPE html><html><body><pre>curl <a href="https://example.com">https://example.com</a> -I</pre></body></html>',
    });
    expect(preLinkMd).toContain('```\ncurl https://example.com -I\n```');

    const cellBlocks =
      '<!DOCTYPE html><html><body><table><tr><th>Metric</th><th>Values</th></tr><tr><td>Throughput</td><td><div>10</div><div>20</div></td></tr></table></body></html>';
    const cellMd = briefMarkdownFallback({ title: 'Table', summary: 'Summary', text: cellBlocks });
    expect(cellMd).toContain('| Throughput | 10 20 |');

    // Spanning header (`colspan`) and wider body rows normalize to full GFM column
    // width and keep every cell visible when parsed into a rendered GFM table.
    const spanningHtml =
      '<!DOCTYPE html><html><body><table><thead><tr><th colspan="2">Metrics</th></tr></thead><tbody><tr><td>Latency</td><td>12 ms</td></tr></tbody></table></body></html>';
    const spanningMd = briefMarkdownFallback({
      title: 'Spanning',
      summary: 'Summary',
      text: spanningHtml,
    });
    expect(spanningMd).toContain('| Metrics |  |\n| --- | --- |\n| Latency | 12 ms |');
    const renderedTree = JSON.stringify(parseMarkdownTree(spanningMd));
    expect(renderedTree).toContain('Latency');
    expect(renderedTree).toContain('12 ms');

    // `rowspan` cells preserve column alignment so `20 ms` stays under Latency (col 1).
    const rowspanHtml =
      '<!DOCTYPE html><html><body><table><thead><tr><th>Region</th><th>Latency</th></tr></thead><tbody><tr><td rowspan="2">US</td><td>10 ms</td></tr><tr><td>20 ms</td></tr></tbody></table></body></html>';
    const rowspanMd = briefMarkdownFallback({
      title: 'Rowspan',
      summary: 'Summary',
      text: rowspanHtml,
    });
    expect(rowspanMd).toContain(
      '| Region | Latency |\n| --- | --- |\n| US | 10 ms |\n|  | 20 ms |',
    );
    const rowspanTree = parseMarkdownTree(rowspanMd);
    const tableEl = rowspanTree.children.find(
      (node) => node.type === 'element' && node.tagName === 'table',
    );
    expect(tableEl?.type).toBe('element');
    const tbody =
      tableEl?.type === 'element'
        ? tableEl.children.find((node) => node.type === 'element' && node.tagName === 'tbody')
        : undefined;
    const bodyRows =
      tbody?.type === 'element'
        ? tbody.children.filter((node) => node.type === 'element' && node.tagName === 'tr')
        : [];
    const secondRowCells =
      bodyRows[1]?.type === 'element'
        ? bodyRows[1].children.filter((node) => node.type === 'element' && node.tagName === 'td')
        : [];
    // Second body row (`|  | 20 ms |`): col 0 (Region) empty, col 1 (Latency) holds `20 ms`.
    expect(secondRowCells).toHaveLength(2);
    expect(secondRowCells[0]?.type === 'element' ? secondRowCells[0].children : null).toEqual([]);
    expect(
      secondRowCells[1]?.type === 'element' && secondRowCells[1].children[0]?.type === 'text'
        ? secondRowCells[1].children[0].value
        : null,
    ).toBe('20 ms');

    // HTML5 `rowspan="0"` spans the rest of `<tbody>` and resets cleanly at `<tfoot>`.
    const rowspanZeroHtml =
      '<!DOCTYPE html><html><body><table><thead><tr><th>Region</th><th>Latency</th></tr></thead><tbody><tr><td rowspan="0">US</td><td>10 ms</td></tr><tr><td>20 ms</td></tr></tbody><tfoot><tr><td>Total</td><td>30 ms</td></tr></tfoot></table></body></html>';
    const rowspanZeroMd = briefMarkdownFallback({
      title: 'RowspanZero',
      summary: 'Summary',
      text: rowspanZeroHtml,
    });
    expect(rowspanZeroMd).toContain(
      '| Region | Latency |\n| --- | --- |\n| US | 10 ms |\n|  | 20 ms |\n| Total | 30 ms |',
    );
    const zeroTree = parseMarkdownTree(rowspanZeroMd);
    const zeroTable = zeroTree.children.find(
      (node) => node.type === 'element' && node.tagName === 'table',
    );
    const zeroTbody =
      zeroTable?.type === 'element'
        ? zeroTable.children.find((node) => node.type === 'element' && node.tagName === 'tbody')
        : undefined;
    const zeroRows =
      zeroTbody?.type === 'element'
        ? zeroTbody.children.filter((node) => node.type === 'element' && node.tagName === 'tr')
        : [];
    const zeroRow2Cells =
      zeroRows[1]?.type === 'element'
        ? zeroRows[1].children.filter((node) => node.type === 'element' && node.tagName === 'td')
        : [];
    const zeroFooterCells =
      zeroRows[2]?.type === 'element'
        ? zeroRows[2].children.filter((node) => node.type === 'element' && node.tagName === 'td')
        : [];
    expect(zeroRow2Cells[0]?.type === 'element' ? zeroRow2Cells[0].children : null).toEqual([]);
    expect(
      zeroRow2Cells[1]?.type === 'element' && zeroRow2Cells[1].children[0]?.type === 'text'
        ? zeroRow2Cells[1].children[0].value
        : null,
    ).toBe('20 ms');
    expect(
      zeroFooterCells[0]?.type === 'element' && zeroFooterCells[0].children[0]?.type === 'text'
        ? zeroFooterCells[0].children[0].value
        : null,
    ).toBe('Total');

    // Empty `<tr></tr>` advances active rowspans so `EU` aligns under Region (col 0).
    const emptyRowHtml =
      '<!DOCTYPE html><html><body><table><thead><tr><th>Region</th><th>Latency</th></tr></thead><tbody><tr><td rowspan="2">US</td><td>10 ms</td></tr><tr></tr><tr><td>EU</td><td>20 ms</td></tr></tbody></table></body></html>';
    const emptyRowMd = briefMarkdownFallback({
      title: 'EmptyRow',
      summary: 'Summary',
      text: emptyRowHtml,
    });
    expect(emptyRowMd).toContain(
      '| Region | Latency |\n| --- | --- |\n| US | 10 ms |\n| EU | 20 ms |',
    );
    const emptyRowTree = parseMarkdownTree(emptyRowMd);
    const emptyTable = emptyRowTree.children.find(
      (node) => node.type === 'element' && node.tagName === 'table',
    );
    const emptyTbody =
      emptyTable?.type === 'element'
        ? emptyTable.children.find((node) => node.type === 'element' && node.tagName === 'tbody')
        : undefined;
    const emptyRows =
      emptyTbody?.type === 'element'
        ? emptyTbody.children.filter((node) => node.type === 'element' && node.tagName === 'tr')
        : [];
    const euCells =
      emptyRows[1]?.type === 'element'
        ? emptyRows[1].children.filter((node) => node.type === 'element' && node.tagName === 'td')
        : [];
    expect(euCells).toHaveLength(2);
    expect(
      euCells[0]?.type === 'element' && euCells[0].children[0]?.type === 'text'
        ? euCells[0].children[0].value
        : null,
    ).toBe('EU');
    expect(
      euCells[1]?.type === 'element' && euCells[1].children[0]?.type === 'text'
        ? euCells[1].children[0].value
        : null,
    ).toBe('20 ms');

    // Adversarial wide/tall spanning table falls back to bounded O(n) output.
    const wideRow = `<tr>${'<td colspan="64">x</td>'.repeat(200)}</tr>`;
    const tallRows = '<tr><td>v</td></tr>'.repeat(1_000);
    const adversarialHtml = `<!DOCTYPE html><html><body><table>${wideRow}${tallRows}</table></body></html>`;
    const boundedMd = briefMarkdownFallback({
      title: 'Adversarial',
      summary: 'Summary',
      text: adversarialHtml,
    });
    expect(boundedMd.length).toBeLessThan(256 * 1024);
    expect(boundedMd).toContain('- v');
  });
});

describe('Briefs pane Rich HTML rendering, theme sync, toggle, links, and invariants', () => {
  async function renderBriefInPane(
    brief: Artifact,
    options: {
      richHtmlSetting?: boolean | 'omitted';
      openThread?: (id: string, destination?: unknown) => void;
      capabilities?: readonly string[];
    } = {},
  ) {
    const config =
      options.richHtmlSetting === 'omitted'
        ? { ...defaultConfig, briefs: undefined }
        : {
            ...defaultConfig,
            briefs: { richHtml: options.richHtmlSetting ?? false },
          };
    const initialTab = {
      id: 'briefs' as const,
      kind: 'briefs' as const,
      briefId: brief.id,
      briefThreadId: brief.threadId,
    };
    localStorage.setItem(
      `river-pilot-workspace-${owner.id}`,
      JSON.stringify({ tabs: [initialTab], active: 'briefs', document: '' }),
    );
    const history = createNavigation({ thread: owner.id, document: initialTab }, localStorage);
    const openThread = options.openThread ?? vi.fn();
    const capabilities = options.capabilities ?? [RICH_HTML_BRIEFS_CAPABILITY];

    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={capabilities}>
          <ThreadTitles.Provider
            value={{ 'other-thread': 'Related Thread', [owner.id]: owner.title }}
          >
            <OpenThread.Provider value={openThread}>
              <NavigationContext.Provider value={{ history, entry: history.getState().current }}>
                <RecordPane
                  save={vi.fn()}
                  finish={vi.fn()}
                  actionsTarget={document.body as HTMLDivElement}
                  config={config}
                  warps={[warp]}
                  threads={[owner]}
                  reveal={() => {}}
                  takeover
                  showChat={() => {}}
                  revealChat={() => {}}
                  thread={owner}
                  openPalette={() => {}}
                  fail={() => {}}
                  select={() => {}}
                  dates={{ from: '', to: '' }}
                  setDates={() => {}}
                />
              </NavigationContext.Provider>
            </OpenThread.Provider>
          </ThreadTitles.Provider>
        </DaemonCapabilities.Provider>,
      );
    });
    return { openThread };
  }

  it('renders HTML briefs inline in a scriptless sandboxed frame even when setting is OFF, syncs data-theme live, and toggles Rendered/Source', async () => {
    document.documentElement.dataset.theme = 'dark';
    await renderBriefInPane(htmlBrief, { richHtmlSetting: false });

    // Rendered / Source toggle in Briefs header (no Live button).
    const buttons = [
      ...container.querySelectorAll<HTMLButtonElement>('.document-view-actions button'),
    ];
    expect(buttons.map((b) => b.textContent)).toEqual(['Rendered', 'Source']);
    expect(buttons[0].getAttribute('aria-pressed')).toBe('true');
    expect(buttons[1].getAttribute('aria-pressed')).toBe('false');

    // Sandboxed iframe uses opaque-origin river-pilot-page: without allow-same-origin and with allowScripts: false.
    const iframe = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    expect(iframe).not.toBeNull();
    expect(iframe.getAttribute('sandbox')).toBe('allow-scripts');
    expect(iframe.getAttribute('sandbox')).not.toContain('allow-same-origin');
    expect(iframe.hasAttribute('srcdoc')).toBe(false);
    expect(iframe.getAttribute('src')).toMatch(/^river-pilot-page:\/\/brief-sess-1\//);

    expect(openedSessions).toHaveLength(1);
    expect(openedSessions[0].allowScripts).toBe(false);
    expect(openedSessions[0].cwd).toBeNull();
    expect(openedSessions[0].host).toBeNull();
    expect(openedSessions[0].html).toContain('data-theme="dark"');
    expect(openedSessions[0].html).toContain('<svg viewBox="0 0 200 60"');

    // Switching River Pilot's theme dynamically re-renders the brief with data-theme="light".
    await act(async () => {
      document.documentElement.dataset.theme = 'light';
    });
    expect(openedSessions).toHaveLength(2);
    expect(openedSessions[1].html).toContain('data-theme="light"');
    expect(closedSessions).toContain('brief-sess-1');

    // Switching to Source unmounts iframe and shows raw HTML source editor.
    await act(async () => {
      buttons[1].click();
    });
    expect(container.querySelector('iframe.html-preview')).toBeNull();
    const editor = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Brief HTML"]',
    );
    expect(editor).not.toBeNull();
    expect(editor?.value).toContain('<!DOCTYPE html>');

    // Temporarily editing/breaking the doctype in Source keeps the editor mounted
    // and preserves Rendered/Source chrome without flipping mid-typing.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(editor!, 'temporary partial edit');
      editor!.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(container.querySelector('textarea[aria-label="Brief HTML"]')).toBe(editor);
    expect(
      [...container.querySelectorAll<HTMLButtonElement>('.document-view-actions button')].map(
        (b) => b.textContent,
      ),
    ).toEqual(['Rendered', 'Source']);

    // Restore HTML source, then switch back to Rendered.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(editor!, SAMPLE_HTML_BRIEF);
      editor!.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const renderedAgain = container.querySelector<HTMLButtonElement>(
      '.document-view-actions button',
    )!;
    await act(async () => {
      renderedAgain.click();
    });
    expect(container.querySelector('iframe.html-preview')).not.toBeNull();
  });

  it('renders dual-field HTML briefs (html + Markdown fallback text) inline on macOS/Linux and edits full HTML in Source', async () => {
    const dualBrief: Artifact = {
      ...htmlBrief,
      id: 'dual-brief-1',
      text: '# System Overview\n\nSee [Related thread](thread:other-thread).',
      html: SAMPLE_HTML_BRIEF,
    };
    vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
      const id = (input as { id?: string } | undefined)?.id;
      if (operation === 'plan' && id === dualBrief.id) return Promise.resolve({ ...dualBrief });
      if (operation === 'plans') return Promise.resolve({ plans: [] });
      if (operation === 'set_brief_state') return Promise.resolve({});
      return new Promise(() => {});
    });

    await renderBriefInPane(dualBrief, { richHtmlSetting: false });
    expect(container.querySelector('iframe.html-preview')).not.toBeNull();
    expect(openedSessions[0].html).toContain('<svg viewBox="0 0 200 60"');

    const sourceButton = container.querySelectorAll<HTMLButtonElement>(
      '.document-view-actions button',
    )[1];
    await act(async () => {
      sourceButton.click();
    });
    const editor = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Brief HTML"]',
    );
    expect(editor?.value).toContain('<!DOCTYPE html>');
  });

  it('falls back to readable Markdown with clickable citations on Windows for both dual-field and legacy HTML-only briefs', async () => {
    const platformSpy = vi.spyOn(navigator, 'platform', 'get').mockReturnValue('Win32');
    try {
      const openThread = vi.fn();
      await renderBriefInPane(htmlBrief, { richHtmlSetting: true, openThread });

      // No iframe on Windows (where the isolated WebKit preview bridge is absent).
      expect(container.querySelector('iframe.html-preview')).toBeNull();
      expect(container.querySelector('.markdown')).not.toBeNull();
      expect(container.textContent).toContain('System Overview');
      expect(container.textContent).toContain('Ingest');

      // Citations extracted into clickable Markdown links/chips still route in-app.
      const threadChip = [
        ...container.querySelectorAll<HTMLElement>('.markdown a, .markdown button'),
      ].find((el) => el.textContent?.includes('Related thread'));
      expect(threadChip).toBeDefined();
      await act(async () => {
        threadChip!.click();
      });
      expect(openThread).toHaveBeenCalledWith('other-thread');

      const externalLink = [...container.querySelectorAll<HTMLAnchorElement>('.markdown a')].find(
        (link) => link.textContent === 'External report',
      );
      expect(externalLink).toBeDefined();
      await act(async () => {
        externalLink!.click();
      });
      expect(openUrl).toHaveBeenCalledWith('https://example.com/report');

      // Source toggle still reveals the full HTML document on Windows.
      const buttons = [
        ...container.querySelectorAll<HTMLButtonElement>('.document-view-actions button'),
      ];
      expect(buttons.map((b) => b.textContent)).toEqual(['Rendered', 'Source']);
      await act(async () => {
        buttons[1].click();
      });
      const editor = container.querySelector<HTMLTextAreaElement>(
        'textarea[aria-label="Brief HTML"]',
      );
      expect(editor?.value).toContain('<!DOCTYPE html>');
    } finally {
      platformSpy.mockRestore();
    }
  });

  it('blocks saving HTML brief edits to a rolled-back daemon lacking rich_html_briefs and allows them once supported', async () => {
    const dualBrief: Artifact = {
      ...htmlBrief,
      id: 'rollback-brief-1',
      text: '# Fallback Markdown',
      html: SAMPLE_HTML_BRIEF,
    };
    const savedCalls: Array<{ op: string; input: unknown }> = [];
    vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
      if (operation === 'plan' && (input as { id?: string })?.id === dualBrief.id) {
        return Promise.resolve({ ...dualBrief });
      }
      if (operation === 'plans') return Promise.resolve({ plans: [] });
      if (operation === 'set_brief_state') return Promise.resolve({});
      if (operation === 'update_note') {
        savedCalls.push({ op: operation, input });
        return Promise.resolve({
          ...dualBrief,
          revision: dualBrief.revision + 1,
          html: (input as { plan: string }).plan,
        });
      }
      return new Promise(() => {});
    });

    // 1. Rolled-back owning daemon lacking `rich_html_briefs`.
    await renderBriefInPane(dualBrief, { richHtmlSetting: false, capabilities: [] });
    const sourceBtn = container.querySelectorAll<HTMLButtonElement>(
      '.document-view-actions button',
    )[1];
    await act(async () => {
      sourceBtn.click();
    });
    const editor = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Brief HTML"]',
    )!;
    const editedHtml = `${SAMPLE_HTML_BRIEF}\n<!-- edited -->`;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(editor, editedHtml);
      editor.dispatchEvent(new Event('input', { bubbles: true }));
    });
    // Trigger save shortcut (Ctrl+S / Cmd+S) on `.plan-session`.
    const sessionEl = container.querySelector<HTMLElement>('.plan-session')!;
    await act(async () => {
      sessionEl.dispatchEvent(
        new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true, cancelable: true }),
      );
    });
    expect(savedCalls).toHaveLength(0);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(
      'does not support saving HTML briefs yet',
    );

    // Renaming an HTML brief on a rolled-back daemon is also blocked so the old
    // `update_artifact` cannot silently drop `html` on a title-only save.
    const commands: { current: EditorCommands | null } = { current: null };
    await act(async () => root.unmount());
    root = createRoot(container);
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={[]}>
          <PlanPane
            thread={owner}
            plan={dualBrief}
            view={vi.fn()}
            openPalette={vi.fn()}
            saved={vi.fn()}
            trashed={vi.fn()}
            commands={commands}
            viewActions={null}
            changed={vi.fn()}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    await expect(commands.current!.rename!('Renamed Brief')).rejects.toThrow(
      /does not support updating HTML briefs/,
    );
    expect(savedCalls).toHaveLength(0);

    // 2. Upgraded owning daemon advertising `rich_html_briefs` allows saving HTML edits.
    await act(async () => root.unmount());
    root = createRoot(container);
    localStorage.clear();
    await renderBriefInPane(dualBrief, {
      richHtmlSetting: false,
      capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
    });
    const sourceBtn2 = container.querySelectorAll<HTMLButtonElement>(
      '.document-view-actions button',
    )[1];
    await act(async () => {
      sourceBtn2.click();
    });
    const editor2 = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Brief HTML"]',
    )!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(editor2, editedHtml);
      editor2.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const sessionEl2 = container.querySelector<HTMLElement>('.plan-session')!;
    await act(async () => {
      sessionEl2.dispatchEvent(
        new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true, cancelable: true }),
      );
    });
    expect(savedCalls).toHaveLength(1);
    expect((savedCalls[0].input as { plan: string }).plan).toBe(editedHtml);

    // 3. Intentionally converting an HTML brief to plain Markdown in Source sends
    // explicit `format: 'markdown'` so the daemon knows the conversion is intentional.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(editor2, '# Converted to Markdown');
      editor2.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      sessionEl2.dispatchEvent(
        new KeyboardEvent('keydown', { key: 's', ctrlKey: true, bubbles: true, cancelable: true }),
      );
    });
    expect(savedCalls).toHaveLength(2);
    expect(savedCalls[1].input).toMatchObject({
      plan: '# Converted to Markdown',
      format: 'markdown',
    });
  });

  it('surfaces recoveredHtml after a rollback fallback edit with Restore HTML and Keep Markdown actions', async () => {
    const recoveredBrief: Artifact = {
      ...htmlBrief,
      id: 'recovered-brief-1',
      text: '# System Overview\n\nEdited during rollback',
      html: undefined,
      recoveredHtml: SAMPLE_HTML_BRIEF,
      recoveredHtmlRevision: 1,
      revision: 2,
    };
    const calls: Array<{ op: string; input: unknown }> = [];
    vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
      if (operation === 'plan' && (input as { id?: string })?.id === recoveredBrief.id) {
        return Promise.resolve({ ...recoveredBrief });
      }
      if (operation === 'plans') return Promise.resolve({ plans: [] });
      if (operation === 'set_brief_state') return Promise.resolve({});
      if (operation === 'update_note') {
        calls.push({ op: operation, input });
        const body = input as { plan: string; format?: string };
        return Promise.resolve({
          ...recoveredBrief,
          revision: recoveredBrief.revision + 1,
          text: body.format === 'markdown' ? body.plan : '# System Overview',
          html: body.format === 'markdown' ? undefined : body.plan,
          recoveredHtml: undefined,
          recoveredHtmlRevision: undefined,
        });
      }
      return new Promise(() => {});
    });

    await renderBriefInPane(recoveredBrief, {
      richHtmlSetting: false,
      capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
    });
    expect(container.textContent).toContain('prior HTML version (r1) is still available');

    const restoreBtn = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent === 'Restore HTML',
    )!;
    expect(restoreBtn).toBeDefined();
    await act(async () => {
      restoreBtn.click();
    });
    expect(calls).toHaveLength(1);
    expect(calls[0].input).toMatchObject({ plan: SAMPLE_HTML_BRIEF });
    expect(container.querySelector('iframe.html-preview')).not.toBeNull();

    // Test explicit Keep Markdown action too (using a fresh brief ID so the
    // saved revision from Restore HTML above isn't served from planStore cache).
    const recoveredBrief2: Artifact = {
      ...recoveredBrief,
      id: 'recovered-brief-2',
    };
    vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
      if (operation === 'plan' && (input as { id?: string })?.id === recoveredBrief2.id) {
        return Promise.resolve({ ...recoveredBrief2 });
      }
      if (operation === 'plans') return Promise.resolve({ plans: [] });
      if (operation === 'set_brief_state') return Promise.resolve({});
      if (operation === 'update_note') {
        calls.push({ op: operation, input });
        const body = input as { plan: string; format?: string };
        return Promise.resolve({
          ...recoveredBrief2,
          revision: recoveredBrief2.revision + 1,
          text: body.plan,
          html: undefined,
          recoveredHtml: undefined,
          recoveredHtmlRevision: undefined,
        });
      }
      return new Promise(() => {});
    });
    await act(async () => root.unmount());
    root = createRoot(container);
    localStorage.clear();
    await renderBriefInPane(recoveredBrief2, {
      richHtmlSetting: false,
      capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
    });
    const keepMdBtn = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent === 'Keep Markdown',
    )!;
    expect(keepMdBtn).toBeDefined();
    await act(async () => {
      keepMdBtn.click();
    });
    expect(calls).toHaveLength(2);
    expect(calls[1].input).toMatchObject({
      plan: recoveredBrief2.text,
      format: 'markdown',
    });
  });

  it('keeps recoveredHtml unresolved during Live autosaves and preserves edits typed during delayed recovery saves', async () => {
    vi.useFakeTimers();
    try {
      const recoveredBrief3: Artifact = {
        ...htmlBrief,
        id: 'recovered-brief-3',
        text: '# System Overview\n\nEdited during rollback',
        html: undefined,
        recoveredHtml: SAMPLE_HTML_BRIEF,
        recoveredHtmlRevision: 1,
        revision: 2,
      };
      let resolveSave!: (value: Artifact) => void;
      const saveCalls: Array<unknown> = [];
      vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
        if (operation === 'plan' && (input as { id?: string })?.id === recoveredBrief3.id) {
          return Promise.resolve({ ...recoveredBrief3 });
        }
        if (operation === 'plans') return Promise.resolve({ plans: [] });
        if (operation === 'set_brief_state') return Promise.resolve({});
        if (operation === 'update_note') {
          saveCalls.push(input);
          return new Promise<Artifact>((resolve) => {
            resolveSave = resolve;
          });
        }
        return new Promise(() => {});
      });

      await renderBriefInPane(recoveredBrief3, {
        richHtmlSetting: false,
        capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
      });

      // Switch to Live mode and type: autosave must NOT dismiss recoveredHtml.
      const liveBtn = [
        ...container.querySelectorAll<HTMLButtonElement>('.document-view-actions button'),
      ].find((b) => b.textContent === 'Live')!;
      await act(async () => {
        liveBtn.click();
      });
      const editor = container.querySelector<HTMLTextAreaElement>(
        'textarea[aria-label="Brief Markdown"]',
      )!;
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      await act(async () => {
        setter.call(editor, '# Live edit before choosing');
        editor.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await act(async () => {
        vi.advanceTimersByTime(1500);
      });
      expect(saveCalls).toHaveLength(0);
      expect(container.textContent).toContain('prior HTML version (r1) is still available');

      // Ordinary Cmd+S also refuses to silently dismiss recoveredHtml.
      const sessionEl = container.querySelector<HTMLElement>('.plan-session')!;
      await act(async () => {
        sessionEl.dispatchEvent(
          new KeyboardEvent('keydown', {
            key: 's',
            ctrlKey: true,
            bubbles: true,
            cancelable: true,
          }),
        );
      });
      expect(saveCalls).toHaveLength(0);
      expect(container.textContent).toContain('Choose Restore HTML or Keep Markdown');

      // Click Keep Markdown (starts delayed request), then type MORE text before
      // the server responds: the newer typed draft must be preserved and rebased.
      const keepMdBtn = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
        (b) => b.textContent === 'Keep Markdown',
      )!;
      await act(async () => {
        keepMdBtn.click();
      });
      expect(saveCalls).toHaveLength(1);
      expect(saveCalls[0]).toMatchObject({
        plan: '# Live edit before choosing',
        format: 'markdown',
      });

      // Intervening edit while Keep Markdown request is still in flight:
      await act(async () => {
        setter.call(editor, '# Typed while recovery save was pending');
        editor.dispatchEvent(new Event('input', { bubbles: true }));
      });

      // Server completes the Keep Markdown save with revision 3:
      await act(async () => {
        resolveSave({
          ...recoveredBrief3,
          revision: 3,
          text: '# Live edit before choosing',
          html: undefined,
          recoveredHtml: undefined,
          recoveredHtmlRevision: undefined,
        });
      });

      // The newer intervening edit survives in localStorage, rebased to revision 3!
      const draftKey = `river-pilot-plan-draft-${owner.id}-${recoveredBrief3.id}`;
      const storedDraft = JSON.parse(localStorage.getItem(draftKey) ?? 'null') as {
        revision: number;
        plan: string;
      } | null;
      expect(storedDraft).not.toBeNull();
      expect(storedDraft?.revision).toBe(3);
      expect(storedDraft?.plan).toBe('# Typed while recovery save was pending');
    } finally {
      vi.useRealTimers();
    }
  });

  it('preserves newer edits typed after closing and reopening the pane during delayed Keep Markdown and Restore HTML saves', async () => {
    for (const action of ['Keep Markdown', 'Restore HTML'] as const) {
      const briefId = action === 'Keep Markdown' ? 'reopen-keep-md' : 'reopen-restore-html';
      const recovered: Artifact = {
        ...htmlBrief,
        id: briefId,
        text: '# Initial fallback',
        html: undefined,
        recoveredHtml: SAMPLE_HTML_BRIEF,
        recoveredHtmlRevision: 1,
        revision: 2,
      };
      let resolveSave!: (value: Artifact) => void;
      vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
        if (operation === 'plan' && (input as { id?: string })?.id === briefId) {
          return Promise.resolve({ ...recovered });
        }
        if (operation === 'plans') return Promise.resolve({ plans: [] });
        if (operation === 'set_brief_state') return Promise.resolve({});
        if (operation === 'update_note') {
          return new Promise<Artifact>((resolve) => {
            resolveSave = resolve;
          });
        }
        return new Promise(() => {});
      });

      localStorage.clear();
      await renderBriefInPane(recovered, {
        richHtmlSetting: false,
        capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
      });

      // Enter Editor mode, type Draft A, then trigger the recovery action.
      const editorBtn = [
        ...container.querySelectorAll<HTMLButtonElement>('.document-view-actions button'),
      ].find((b) => b.textContent === 'Editor')!;
      await act(async () => {
        editorBtn.click();
      });
      const editorA = container.querySelector<HTMLTextAreaElement>(
        'textarea[aria-label="Brief Markdown"]',
      )!;
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      await act(async () => {
        setter.call(editorA, '# Draft A');
        editorA.dispatchEvent(new Event('input', { bubbles: true }));
      });

      const actionBtn = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
        (b) => b.textContent === action,
      )!;
      await act(async () => {
        actionBtn.click();
      });

      // Unmount (close) and remount (reopen) the pane while the recovery request is still in flight.
      await act(async () => root.unmount());
      root = createRoot(container);
      await renderBriefInPane(recovered, {
        richHtmlSetting: false,
        capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
      });

      // Type Draft B in the reopened pane while the old pane's recovery save is pending.
      const editorB = container.querySelector<HTMLTextAreaElement>(
        'textarea[aria-label="Brief Markdown"]',
      )!;
      await act(async () => {
        setter.call(editorB, '# Draft B typed after reopen');
        editorB.dispatchEvent(new Event('input', { bubbles: true }));
      });

      // Old pane's recovery save now completes with revision 3: Draft B must survive, rebased to r3!
      await act(async () => {
        resolveSave({
          ...recovered,
          revision: 3,
          text: action === 'Keep Markdown' ? '# Draft A' : '# System Overview',
          html: action === 'Keep Markdown' ? undefined : SAMPLE_HTML_BRIEF,
          recoveredHtml: undefined,
          recoveredHtmlRevision: undefined,
        });
      });

      const draftKey = `river-pilot-plan-draft-${owner.id}-${briefId}`;
      const storedDraft = JSON.parse(localStorage.getItem(draftKey) ?? 'null') as {
        revision: number;
        plan: string;
      } | null;
      expect(storedDraft, action).not.toBeNull();
      expect(storedDraft?.revision, action).toBe(3);
      expect(storedDraft?.plan, action).toBe('# Draft B typed after reopen');

      await act(async () => root.unmount());
      root = createRoot(container);
    }
  });

  it('clears the replaced Markdown draft when Restore HTML completes without intervening edits', async () => {
    const briefId = 'restore-clears-md-draft';
    const recovered: Artifact = {
      ...htmlBrief,
      id: briefId,
      text: '# Fallback Markdown',
      html: undefined,
      recoveredHtml: SAMPLE_HTML_BRIEF,
      recoveredHtmlRevision: 1,
      revision: 2,
    };
    vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
      if (operation === 'plan' && (input as { id?: string })?.id === briefId) {
        return Promise.resolve({ ...recovered });
      }
      if (operation === 'plans') return Promise.resolve({ plans: [] });
      if (operation === 'set_brief_state') return Promise.resolve({});
      if (operation === 'update_note') {
        return Promise.resolve({
          ...recovered,
          revision: 3,
          text: '# System Overview',
          html: SAMPLE_HTML_BRIEF,
          recoveredHtml: undefined,
          recoveredHtmlRevision: undefined,
        });
      }
      return new Promise(() => {});
    });

    await renderBriefInPane(recovered, {
      richHtmlSetting: false,
      capabilities: [RICH_HTML_BRIEFS_CAPABILITY],
    });
    const editorBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.document-view-actions button'),
    ].find((b) => b.textContent === 'Editor')!;
    await act(async () => {
      editorBtn.click();
    });
    const editor = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Brief Markdown"]',
    )!;
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    await act(async () => {
      setter.call(editor, '# Edited fallback before deciding to restore');
      editor.dispatchEvent(new Event('input', { bubbles: true }));
    });

    const restoreBtn = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent === 'Restore HTML',
    )!;
    await act(async () => {
      restoreBtn.click();
    });

    const draftKey = `river-pilot-plan-draft-${owner.id}-${briefId}`;
    expect(localStorage.getItem(draftKey)).toBeNull();
    // Returning to Rendered shows the restored HTML iframe, not the discarded Markdown draft.
    const renderedBtn = container.querySelector<HTMLButtonElement>(
      '.document-view-actions button',
    )!;
    await act(async () => {
      renderedBtn.click();
    });
    expect(container.querySelector('iframe.html-preview')).not.toBeNull();
  });

  it('reconciles same-revision recovery metadata after an owner daemon upgrade without remounting', async () => {
    const rollbackEra: Artifact = {
      ...htmlBrief,
      id: 'same-rev-upgrade',
      text: '# Fallback edited on rollback',
      html: undefined,
      recoveredHtml: undefined,
      recoveredHtmlRevision: undefined,
      revision: 2,
    };
    const refreshedAfterUpgrade: Artifact = {
      ...rollbackEra,
      recoveredHtml: SAMPLE_HTML_BRIEF,
      recoveredHtmlRevision: 1,
    };
    const commands: { current: EditorCommands | null } = { current: null };
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={[RICH_HTML_BRIEFS_CAPABILITY]}>
          <PlanPane
            thread={owner}
            plan={rollbackEra}
            view={vi.fn()}
            openPalette={vi.fn()}
            saved={vi.fn()}
            trashed={vi.fn()}
            commands={commands}
            viewActions={null}
            changed={vi.fn()}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    expect(container.textContent).not.toContain('Restore HTML');

    // Same-revision refresh arrives with `recoveredHtml` after daemon upgrade.
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={[RICH_HTML_BRIEFS_CAPABILITY]}>
          <PlanPane
            thread={owner}
            plan={refreshedAfterUpgrade}
            view={vi.fn()}
            openPalette={vi.fn()}
            saved={vi.fn()}
            trashed={vi.fn()}
            commands={commands}
            viewActions={null}
            changed={vi.fn()}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    expect(container.textContent).toContain('Restore HTML');
    expect(container.textContent).toContain('Keep Markdown');
  });

  it('keeps Markdown briefs rendering as Markdown when Rich HTML briefs setting is ON', async () => {
    await renderBriefInPane(markdownBrief, { richHtmlSetting: true });

    expect(container.querySelector('iframe.html-preview')).toBeNull();
    expect(container.querySelector('.markdown')).not.toBeNull();
    expect(container.textContent).toContain('Markdown Status');
    const buttons = [
      ...container.querySelectorAll<HTMLButtonElement>('.document-view-actions button'),
    ];
    expect(buttons.map((b) => b.textContent)).toEqual(['Preview', 'Live', 'Editor']);
  });

  it('routes brief:, plan:, thread:, and https:// links from the isolated preview world and ignores javascript:', async () => {
    const openThread = vi.fn();
    await renderBriefInPane(htmlBrief, { richHtmlSetting: 'omitted', openThread });
    const session = openedSessions[openedSessions.length - 1].session;

    await act(async () => {
      deliverPagePreview({ kind: 'link', session, href: 'thread:other-thread' });
    });
    expect(openThread).toHaveBeenCalledWith('other-thread');

    await act(async () => {
      deliverPagePreview({ kind: 'link', session, href: `plan:${linkedPlan.id}` });
    });
    expect(openThread).toHaveBeenCalledWith(owner.id, {
      document: {
        id: `plan:${linkedPlan.id}`,
        kind: 'plan',
        threadId: owner.id,
        artifactId: linkedPlan.id,
        artifactKind: 'plan',
      },
    });

    await act(async () => {
      deliverPagePreview({ kind: 'link', session, href: 'src/main.rs#L12' });
    });
    expect(invoke).toHaveBeenCalledWith('preview_document', {
      path: 'src/main.rs',
      cwd: owner.cwd,
    });

    await act(async () => {
      deliverPagePreview({ kind: 'link', session, href: 'https://example.com/report' });
    });
    expect(openUrl).toHaveBeenCalledWith('https://example.com/report');

    const callCountBefore = openThread.mock.calls.length + vi.mocked(openUrl).mock.calls.length;
    await act(async () => {
      deliverPagePreview({ kind: 'link', session, href: 'javascript:alert(1)' });
    });
    expect(openThread.mock.calls.length + vi.mocked(openUrl).mock.calls.length).toBe(
      callCountBefore,
    );

    // brief:<id> opens in the workspace side pane without switching/jumping the active thread.
    const threadCallsBeforeBrief = openThread.mock.calls.length;
    await act(async () => {
      deliverPagePreview({ kind: 'link', session, href: `brief:${linkedBrief.id}` });
    });
    expect(openThread).toHaveBeenCalledTimes(threadCallsBeforeBrief);
    await vi.waitFor(() =>
      expect(
        container.querySelector(`[id="tab-plan:${linkedBrief.id}"][aria-selected="true"]`),
      ).not.toBeNull(),
    );
  });
});

describe('Settings toggle for Rich HTML briefs', () => {
  it('renders under Agent -> Briefs, patches config.briefs.richHtml, and hides on older daemons', async () => {
    await act(async () => {
      root.render(
        <Settings
          config={{ ...defaultConfig, briefs: { richHtml: false } }}
          configPath="/fixture/config.toml"
          updates={updates}
          chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
          section={{ page: 'agent', group: 'Briefs' }}
          close={vi.fn()}
          fail={vi.fn()}
        />,
      );
    });

    const toggle = container.querySelector<HTMLInputElement>(
      'label[data-search="briefs.richHtml"] input[type="checkbox"]',
    );
    expect(toggle).not.toBeNull();
    expect(toggle?.checked).toBe(false);
    expect(container.textContent).toContain('Rich HTML briefs');
    expect(container.textContent).toContain('self-contained HTML briefs');

    await act(async () => {
      toggle!.click();
    });
    expect(action).toHaveBeenCalledWith({
      action: 'set_config',
      patch: { briefs: { richHtml: true } },
    });

    // Older daemon omitting `config.briefs` hides the unsupported toggle gracefully.
    await act(async () => {
      root.render(
        <Settings
          config={{ ...defaultConfig, briefs: undefined }}
          configPath="/fixture/config.toml"
          updates={updates}
          chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
          section={{ page: 'agent' }}
          close={vi.fn()}
          fail={vi.fn()}
        />,
      );
    });
    expect(container.querySelector('label[data-search="briefs.richHtml"]')).toBeNull();
  });
});
