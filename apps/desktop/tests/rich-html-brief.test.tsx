// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import { act as action, backend, workflow } from '../src/api';
import { resetBriefStateForTest } from '../src/briefState';
import { Actions, DaemonCapabilities, localActions, OpenThread, ThreadTitles } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import type { EditorCommands } from '../src/editorCommands';
import { PlanPane } from '../src/PlanPane';
import { createNavigation, NavigationContext } from '../src/navigation';
import { clearPageGrants } from '../src/pageBridge';
import { deleteThreadNonceAcks, resetNonceAckCacheForTest } from '../src/HtmlPreview';
import { deliverPagePreview } from '../src/pagePreview';
import { patchBriefSummary, rememberSavedPlan } from '../src/planStore';
import { RecordPane } from '../src/RecordPane';
import { RichHtmlBrief } from '../src/RichHtmlBrief';
import {
  BRIEF_HTML_CSP,
  briefMarkdownFallback,
  isHtmlBrief,
  prepareBriefHtml,
  RICH_HTML_BRIEFS_CAPABILITY,
} from '../src/briefHtml';
import { Settings } from '../src/Settings';
import { defaultConfig, type Artifact, type PageReply, type Thread, type Warp } from '../src/types';
import type { Updates } from '../src/UpdateControls';

import { parseMarkdownTree } from '../src/markdownTree';

const { submitOutbox, outboxSnapshotMock, retrySubmissionMock } = vi.hoisted(() => ({
  submitOutbox: vi.fn<(entry?: { id: string }) => Promise<undefined>>(async () => undefined),
  outboxSnapshotMock: vi.fn(
    (): Array<{ item: { id: string }; state: string; unconfirmed?: boolean }> => [],
  ),
  retrySubmissionMock: vi.fn<(id: string) => Promise<undefined>>(async () => undefined),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock('../src/outbox', async (original) => ({
  ...(await original<typeof import('../src/outbox')>()),
  submit: submitOutbox,
  outboxSnapshot: outboxSnapshotMock,
  retrySubmission: retrySubmissionMock,
}));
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
  allowImages?: boolean;
  storage?: { host: string | null; threadId: string; canonicalPath: string };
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
  clearPageGrants();
  resetNonceAckCacheForTest();
  outboxSnapshotMock.mockReset();
  outboxSnapshotMock.mockReturnValue([]);
  retrySubmissionMock.mockReset();
  retrySubmissionMock.mockResolvedValue(undefined);
  resetBriefStateForTest();
  setHostsForTest({ self: { id: 'local-host', name: 'local' }, hosts: [] });
  document.documentElement.dataset.theme = 'light';
  nextSession = 1;
  openedSessions.length = 0;
  closedSessions.length = 0;
  submitOutbox.mockReset();
  submitOutbox.mockResolvedValue(undefined);

  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'page_preview_open') {
      const { html, cwd, host, allowImages, storage } = args as {
        html: string;
        cwd: string | null;
        host: string | null;
        allowImages?: boolean;
        storage?: { host: string | null; threadId: string; canonicalPath: string };
      };
      const session = `brief-sess-${nextSession++}`;
      // Derive a content-dependent hash so theme toggles and revisions get distinct hashes.
      let hash = 0;
      for (let i = 0; i < html.length; i += 1) {
        hash = ((hash << 5) - hash + html.charCodeAt(i)) | 0;
      }
      const sha256 = `sha-${(hash >>> 0).toString(16).padStart(8, '0')}-${html.length}`;
      openedSessions.push({ session, html, cwd, host, allowImages, storage });
      return {
        session,
        url: `river-pilot-page://${session}/__riverPilot_index__.html`,
        sha256,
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
  clearPageGrants();
  resetNonceAckCacheForTest();
  setHostsForTest({ self: { id: 'local-host', name: 'local' }, hosts: [] });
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
  it('neutralizes external scripts, dangerous URLs, and external embeds while preserving inline scripts, state-id meta, SVG, styles, and safe links', () => {
    const hostile = `<!DOCTYPE html>
<html data-theme="light">
<head>
  <meta name="river-pilot-state-id" content="arch-brief">
  <link rel="stylesheet" href="https://evil.example/a.css">
  <link rel="icon" href="data:image/svg+xml,<svg/>">
  <base href="https://evil.example/">
  <meta http-equiv="refresh" content="0;url=https://evil.example/">
  <meta http-equiv="Content-Security-Policy" content="default-src * 'unsafe-inline'">
  <style>.sheet > h1 { color: var(--green); }</style>
</head>
<body>
  <script src="https://evil.example/app.js"></script>
  <script>window.__inlineInteractive = true;</script>
  <main class="sheet">
    <h1>Safe Title</h1>
    <svg viewBox="0 0 100 50">
      <script href="https://evil.example/svg.js"></script>
      <use href="https://evil.example/sprite.svg#x"></use>
      <rect x="0" y="0" width="100" height="50" />
    </svg>
    <a id="js-link" href="  JaVa\tScRiPt:alert(3)" ping="https://evil.example/ping">Bad</a>
    <a id="data-html" href="data:text/html,<script>alert(4)</script>">Bad data</a>
    <a id="brief-link" href="brief:linked-brief">Good brief</a>
    <a id="anchor-link" href="#section-1">Anchor</a>
    <iframe src="https://evil.example/frame"></iframe>
    <object data="https://evil.example/obj"></object>
    <embed src="https://evil.example/emb">
    <img src="data:image/png;base64,iVBORw0KGgo=">
    <noscript><p title="</noscript><meta http-equiv='refresh' content='0;url=https://evil.example'>"></p></noscript>
    <template shadowrootmode="open"><script>alert('shadow')</script></template>
    <template id="row-tpl"><tr><td>ok</td></tr></template>
    <details open><summary>Details</summary><p>Visible</p></details>
  </main>
</body>
</html>`;

    const prepared = prepareBriefHtml(hostile, 'dark');
    const parsed = new DOMParser().parseFromString(prepared, 'text/html');

    // Theme synced to active mode.
    expect(parsed.documentElement.getAttribute('data-theme')).toBe('dark');

    // Strict zero-network, no-workspace-image interactive CSP injected; hostile CSP & refresh removed.
    const cspMetas = [...parsed.querySelectorAll('meta[http-equiv="Content-Security-Policy"]')];
    expect(cspMetas).toHaveLength(1);
    expect(cspMetas[0].getAttribute('content')).toBe(BRIEF_HTML_CSP);
    expect(BRIEF_HTML_CSP).toContain("default-src 'none'");
    expect(BRIEF_HTML_CSP).toContain("script-src 'unsafe-inline'");
    expect(BRIEF_HTML_CSP).toContain("style-src 'unsafe-inline'");
    expect(BRIEF_HTML_CSP).toContain('img-src data: blob:');
    expect(BRIEF_HTML_CSP).toContain("form-action 'none'");
    expect(BRIEF_HTML_CSP).toContain("base-uri 'none'");
    expect(BRIEF_HTML_CSP).toContain("frame-src 'none'");
    expect(parsed.querySelector('meta[http-equiv="refresh"]')).toBeNull();
    expect(parsed.querySelector('meta[name="river-pilot-state-id"]')?.getAttribute('content')).toBe(
      'arch-brief',
    );

    // Base fallback tokens prepended before author style so author styles win cascade.
    const styles = [...parsed.head.querySelectorAll('style')];
    expect(styles.length).toBeGreaterThanOrEqual(2);
    expect(styles[0].getAttribute('data-river-pilot-brief-base')).toBe('true');
    expect(styles[0].textContent).toContain(':root[data-theme="dark"]');
    expect(styles[0].textContent).toContain('--surface-subtle');
    expect(styles[0].textContent).toContain('--green');
    expect(styles[1].textContent).toContain('.sheet > h1');

    // External scripts, embeds, noscript, declarative shadow DOM, ping, and dangerous URLs stripped.
    expect(parsed.querySelectorAll('script[src], script[href]')).toHaveLength(0);
    expect(parsed.querySelectorAll('noscript, template[shadowrootmode]')).toHaveLength(0);
    expect(prepared).not.toContain('evil.example');
    expect(parsed.querySelectorAll('iframe, object, embed, base')).toHaveLength(0);
    expect(parsed.querySelectorAll('link[rel="stylesheet"]')).toHaveLength(0);
    expect(parsed.querySelectorAll('link[rel="icon"]')).toHaveLength(1);
    expect(parsed.querySelector('#js-link')?.hasAttribute('href')).toBe(false);
    expect(parsed.querySelector('#js-link')?.hasAttribute('ping')).toBe(false);
    expect(parsed.querySelector('#data-html')?.hasAttribute('href')).toBe(false);
    expect(parsed.querySelector('use')?.hasAttribute('href')).toBe(false);

    // Inline script, plain template, SVG, details, data image, and safe links preserved.
    const inlineScripts = [...parsed.querySelectorAll('script')];
    expect(inlineScripts).toHaveLength(1);
    expect(inlineScripts[0].textContent).toContain('__inlineInteractive');
    expect(parsed.querySelector('template#row-tpl')).not.toBeNull();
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
      pageReplies?: boolean;
      openThread?: (id: string, destination?: unknown) => void;
      explain?: (threadId: string, prompt: string) => Promise<unknown>;
      capabilities?: readonly string[];
      activeThread?: Thread;
      threads?: Thread[];
    } = {},
  ) {
    const config =
      options.richHtmlSetting === 'omitted'
        ? { ...defaultConfig, pageReplies: options.pageReplies ?? false, briefs: undefined }
        : {
            ...defaultConfig,
            pageReplies: options.pageReplies ?? false,
            briefs: { richHtml: options.richHtmlSetting ?? false },
          };
    const activeThread = options.activeThread ?? owner;
    const allThreads = options.threads ?? [activeThread];
    const initialTab = {
      id: 'briefs' as const,
      kind: 'briefs' as const,
      briefId: brief.id,
      briefThreadId: brief.threadId,
    };
    localStorage.setItem(
      `river-pilot-workspace-${activeThread.id}`,
      JSON.stringify({ tabs: [initialTab], active: 'briefs', document: '' }),
    );
    const history = createNavigation(
      { thread: activeThread.id, document: initialTab },
      localStorage,
    );
    const openThread = options.openThread ?? vi.fn();
    const explain = options.explain ?? vi.fn(async () => undefined);
    const capabilities = options.capabilities ?? [RICH_HTML_BRIEFS_CAPABILITY];

    await act(async () => {
      root.render(
        <Actions.Provider value={{ ...localActions, explain }}>
          <DaemonCapabilities.Provider value={capabilities}>
            <ThreadTitles.Provider
              value={Object.fromEntries([
                ['other-thread', 'Related Thread'],
                ...allThreads.map((item) => [item.id, item.title]),
              ])}
            >
              <OpenThread.Provider value={openThread}>
                <NavigationContext.Provider value={{ history, entry: history.getState().current }}>
                  <RecordPane
                    save={vi.fn()}
                    finish={vi.fn()}
                    actionsTarget={document.body as HTMLDivElement}
                    config={config}
                    warps={[warp]}
                    threads={allThreads}
                    reveal={() => {}}
                    takeover
                    showChat={() => {}}
                    revealChat={() => {}}
                    thread={activeThread}
                    openPalette={() => {}}
                    fail={() => {}}
                    select={() => {}}
                    dates={{ from: '', to: '' }}
                    setDates={() => {}}
                  />
                </NavigationContext.Provider>
              </OpenThread.Provider>
            </ThreadTitles.Provider>
          </DaemonCapabilities.Provider>
        </Actions.Provider>,
      );
    });
    return { openThread, explain };
  }

  it('renders HTML briefs inline in an opaque-origin sandboxed frame without workspace images even when setting is OFF, syncs data-theme live, and toggles Rendered/Source', async () => {
    document.documentElement.dataset.theme = 'dark';
    await renderBriefInPane(htmlBrief, { richHtmlSetting: false });

    // Rendered / Source toggle in Briefs header (no Live button).
    const buttons = [
      ...container.querySelectorAll<HTMLButtonElement>('.document-view-actions button'),
    ];
    expect(buttons.map((b) => b.textContent)).toEqual(['Rendered', 'Source']);
    expect(buttons[0].getAttribute('aria-pressed')).toBe('true');
    expect(buttons[1].getAttribute('aria-pressed')).toBe('false');

    // Sandboxed iframe uses opaque-origin river-pilot-page: without allow-same-origin,
    // and blocks workspace images (cwd: null, allowImages: false).
    const iframe = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    expect(iframe).not.toBeNull();
    expect(iframe.getAttribute('sandbox')).toBe('allow-scripts');
    expect(iframe.getAttribute('sandbox')).not.toContain('allow-same-origin');
    expect(iframe.hasAttribute('srcdoc')).toBe(false);
    expect(iframe.getAttribute('src')).toMatch(/^river-pilot-page:\/\/brief-sess-1\//);

    expect(openedSessions).toHaveLength(1);
    expect(openedSessions[0].allowImages).toBe(false);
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

  it('renders native-styled inline multi-question decision cards inside Rich HTML briefs with Additional note, Send/Ignore/Explain triggers, and pageState persistence', async () => {
    // Plain static HTML brief does NOT inject the interactive questions runtime.
    const plainPrepared = prepareBriefHtml(
      '<!DOCTYPE html><html><head><title>Plain</title></head><body><p>Hello</p></body></html>',
      'light',
    );
    expect(plainPrepared).not.toContain('data-river-pilot-brief-ui');

    const decisionBriefHtml = `<!DOCTYPE html>
<html><head><meta name="river-pilot-state-id" content="rollout-card"><title>Rollout Decision</title><script id="author-head-script">window.RiverPilotBrief.onStateRestore(function(){});</script></head>
<body>
  <h1>Rollout Plan</h1>
  <section data-rp-questions>
    <script type="application/json">
    {
      "id": "rollout-q",
      "questions": [
        {
          "id": "schedule",
          "question": "Which rollout schedule should we adopt?",
          "options": ["Canary first", "Full rollout"],
          "recommendation": "Canary first"
        },
        {
          "id": "gates",
          "question": "Which validation gates must pass?",
          "multiple": true,
          "options": ["Latency soak", "Error budget", "Manual sign-off"]
        }
      ]
    }
    </script>
  </section>
</body></html>`;

    // Markdown fallback & searchable body extract questions/options cleanly (for Windows / BriefList search).
    const mdFallback = briefMarkdownFallback({
      title: 'Rollout Decision',
      summary: 'Summary',
      text: decisionBriefHtml,
    });
    expect(mdFallback).toContain('Which rollout schedule should we adopt?');
    expect(mdFallback).toContain('- Canary first');
    expect(mdFallback).toContain('Which validation gates must pass?');

    const prepared = prepareBriefHtml(decisionBriefHtml, 'dark', { replies: true });
    expect(prepared).toContain('data-river-pilot-brief-ui');
    expect(prepared).toContain('data-rp-replies="on"');
    expect(prepared).toContain('.rp-question-card');

    // Runtime script must precede author `<head>` scripts so `window.RiverPilotBrief` is ready immediately.
    const parsedDoc = new DOMParser().parseFromString(prepared, 'text/html');
    const headScripts = [...parsedDoc.head.querySelectorAll('script')];
    expect(headScripts[0]?.getAttribute('data-river-pilot-brief-ui')).toBe('true');
    expect(headScripts[1]?.id).toBe('author-head-script');
    const runtimeCode = headScripts[0]?.textContent;
    expect(runtimeCode).toBeTruthy();

    // When replies are disabled (`{ replies: false }`), `data-rp-replies="off"` is stamped.
    expect(prepareBriefHtml(decisionBriefHtml, 'dark', { replies: false })).toContain(
      'data-rp-replies="off"',
    );

    const hostSection = parsedDoc
      .querySelector('[data-rp-questions]')!
      .cloneNode(true) as HTMLElement;
    const mountRoot = document.createElement('div');
    mountRoot.append(hostSection);
    document.body.append(mountRoot);

    const posted: unknown[] = [];
    const fakeParent = {
      postMessage: (msg: unknown) => {
        posted.push(msg);
      },
    };
    const origParent = Object.getOwnPropertyDescriptor(window, 'parent');
    Object.defineProperty(window, 'parent', { configurable: true, value: fakeParent });
    delete (window as unknown as Record<string, unknown>).RiverPilotBrief;

    try {
      new Function(runtimeCode!)();

      // On boot, runtime mounts the inline card synchronously from native localStorage.
      expect(mountRoot.querySelector('.rp-question-card')).not.toBeNull();
      expect(mountRoot.textContent).toContain('Input needed · 2 questions');
      expect(mountRoot.textContent).toContain('Choose one');
      expect(mountRoot.textContent).toContain('Select all that apply');
      expect(mountRoot.textContent).toContain('Recommended');
      expect(mountRoot.textContent).toContain('Skip this question');
      expect(mountRoot.textContent).toContain('Additional note');

      const sendBtn = () => mountRoot.querySelector<HTMLButtonElement>('.rp-btn-primary')!;
      const ignoreBtn = () =>
        [...mountRoot.querySelectorAll<HTMLButtonElement>('.rp-btn-secondary')].find(
          (b) => b.textContent === 'Ignore',
        )!;
      const explainBtn = () =>
        [...mountRoot.querySelectorAll<HTMLButtonElement>('.rp-btn-secondary')].find(
          (b) => b.textContent === 'Explain' || b.textContent === 'Asked',
        )!;
      expect(sendBtn().disabled).toBe(true);

      // Clicking options, pressing shortcut keys, and typing in Additional note ONLY save pageState —
      // NEVER send river-pilot.reply or river-pilot.explain — and focus stays on the option across re-renders!
      posted.length = 0;
      const optCanary = [
        ...mountRoot.querySelectorAll<HTMLButtonElement>('.rp-question-option'),
      ].find((b) => b.textContent?.includes('Canary first'))!;
      optCanary.focus();
      optCanary.click();
      expect(document.activeElement?.textContent).toContain('Canary first');
      document.activeElement!.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'b', bubbles: true, cancelable: true }),
      );
      expect(document.activeElement?.textContent).toContain('Full rollout');
      document.activeElement!.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'a', bubbles: true, cancelable: true }),
      );
      expect(document.activeElement?.textContent).toContain('Canary first');
      expect(sendBtn().disabled).toBe(true); // 2nd question still unanswered

      const optLatency = [
        ...mountRoot.querySelectorAll<HTMLButtonElement>('.rp-question-option'),
      ].find((b) => b.textContent?.includes('Latency soak'))!;
      optLatency.click();
      const optBudget = [
        ...mountRoot.querySelectorAll<HTMLButtonElement>('.rp-question-option'),
      ].find((b) => b.textContent?.includes('Error budget'))!;
      optBudget.click();
      expect(mountRoot.textContent).toContain('2 selected');
      expect(sendBtn().disabled).toBe(false);

      const noteArea = mountRoot.querySelector<HTMLTextAreaElement>('.rp-question-textarea')!;
      noteArea.value = 'Start Tuesday 03:00 PST';
      noteArea.dispatchEvent(new Event('input', { bubbles: true }));

      expect(
        posted.some(
          (m) =>
            typeof m === 'object' &&
            m !== null &&
            ((m as { type?: string }).type === 'river-pilot.reply' ||
              (m as { type?: string }).type === 'river-pilot.explain'),
        ),
      ).toBe(false);
      // Verify state was persisted in native window.localStorage under `rp-questions`.
      const savedDrafts = JSON.parse(localStorage.getItem('rp-questions') ?? '{}') as {
        _rpQuestions?: Record<string, { note?: string }>;
      };
      expect(savedDrafts._rpQuestions?.['rollout-q']?.note).toBe('Start Tuesday 03:00 PST');

      // Clicking Explain sends river-pilot.explain with a correlation nonce and flips Explain -> Asked on matching ack.
      posted.length = 0;
      explainBtn().click();
      const explainMsg = posted.find(
        (m) =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.explain',
      ) as { type: string; questions: string[]; nonce?: string } | undefined;
      expect(explainMsg).toMatchObject({
        type: 'river-pilot.explain',
        questions: ['Which rollout schedule should we adopt?', 'Which validation gates must pass?'],
      });
      expect(explainMsg?.nonce).toBeTruthy();
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: explainMsg!.nonce },
        }),
      );
      expect(explainBtn().textContent).toBe('Asked');
      expect(explainBtn().disabled).toBe(true);

      // Send uses `<button type="button">` (never native form submit, which sandbox="allow-scripts" blocks!).
      expect(sendBtn().type).toBe('button');
      expect(mountRoot.querySelector('form')).toBeNull();

      // Clicking Send sends river-pilot.reply (action: 'send', nonce) and transitions inline to Answered on matching ack.
      posted.length = 0;
      sendBtn().click();
      expect(sendBtn().textContent).toBe('Sending…');
      const sentReply = posted.find(
        (m) =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply',
      ) as
        | {
            type: string;
            action: string;
            text: string;
            data: Record<string, unknown>;
            nonce?: string;
          }
        | undefined;
      expect(sentReply).toBeDefined();
      expect(sentReply!.action).toBe('send');
      expect(sentReply!.nonce).toBeTruthy();
      expect(sentReply!.text).toContain('Canary first');
      expect(sentReply!.text).toContain('Latency soak · Error budget');
      expect(sentReply!.text).toContain('Additional note: Start Tuesday 03:00 PST');
      expect(sentReply!.data).toMatchObject({
        action: 'send',
        cardId: 'rollout-q',
        note: 'Start Tuesday 03:00 PST',
      });

      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: sentReply!.nonce },
        }),
      );
      expect(mountRoot.querySelector('.rp-question-answered')).not.toBeNull();
      expect(mountRoot.textContent).toContain('Answered');
      expect(mountRoot.textContent).toContain('Canary first');
      expect(mountRoot.textContent).toContain('Start Tuesday 03:00 PST');

      // Clicking Edit reopens, and clicking Ignore sends action: 'ignore' with nonce and transitions to Skipped.
      mountRoot.querySelector<HTMLButtonElement>('.rp-question-edit')!.click();
      posted.length = 0;
      ignoreBtn().click();
      const ignoreMsg = posted.find(
        (m) =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply',
      ) as { action?: string; data?: Record<string, unknown>; nonce?: string } | undefined;
      expect(ignoreMsg).toMatchObject({
        type: 'river-pilot.reply',
        action: 'ignore',
        data: expect.objectContaining({ action: 'ignore', skipped: true, cardId: 'rollout-q' }),
      });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: ignoreMsg!.nonce },
        }),
      );
      expect(mountRoot.querySelector('.rp-question-answered')?.textContent).toContain('Skipped');

      // Multiple cards correlate acks strictly by nonce (out-of-order acks never credit the wrong card!),
      // and a changed question fingerprint resets saved Answered state back to open.
      const cardElA = document.createElement('div');
      const cardElB = document.createElement('div');
      mountRoot.append(cardElA, cardElB);
      const rp = (
        window as unknown as {
          RiverPilotBrief: {
            mountQuestions: (
              el: Element,
              spec: unknown,
            ) => {
              setSelected: (id: string, v: string[]) => void;
              getValues: () => {
                status: string;
                answers: Record<string, { selected: string[]; text: string; skipped: boolean }>;
              };
            };
          };
        }
      ).RiverPilotBrief;
      const handleA = rp.mountQuestions(cardElA, {
        id: 'multi-a',
        questions: [{ id: 'q1', question: 'Card A?', options: ['A1'] }],
      });
      const handleB = rp.mountQuestions(cardElB, {
        id: 'multi-b',
        questions: [{ id: 'q1', question: 'Card B?', options: ['B1'] }],
      });
      handleA.setSelected('q1', ['A1']);
      handleB.setSelected('q1', ['B1']);
      posted.length = 0;
      cardElA.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      cardElB.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const repliesPosted = posted.filter(
        (m) =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply',
      ) as Array<{ nonce?: string }>;
      expect(repliesPosted).toHaveLength(2);
      // Ack Card B first: ONLY Card B becomes Answered; Card A stays Sending…
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: repliesPosted[1].nonce },
        }),
      );
      expect(cardElB.querySelector('.rp-question-answered')?.textContent).toContain('Answered');
      expect(cardElA.querySelector('.rp-question-answered')).toBeNull();
      expect(cardElA.querySelector<HTMLButtonElement>('.rp-btn-primary')?.textContent).toBe(
        'Sending…',
      );
      // Late ack for Card A reconciles cleanly.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: repliesPosted[0].nonce },
        }),
      );
      expect(cardElA.querySelector('.rp-question-answered')?.textContent).toContain('Answered');

      // Long shared-prefix card IDs still get distinct nonces, and a host-retried `sent` ack
      // after a failed Send commits the submitted snapshot (not subsequent unsent edits).
      const longEl1 = document.createElement('div');
      const longEl2 = document.createElement('div');
      mountRoot.append(longEl1, longEl2);
      const prefix61 = 'x'.repeat(61);
      const longH1 = rp.mountQuestions(longEl1, {
        id: prefix61 + '-one',
        questions: [{ id: 'q1', question: 'Retry snap?', options: ['A1', 'A2'] }],
      });
      const longH2 = rp.mountQuestions(longEl2, {
        id: prefix61 + '-two',
        questions: [{ id: 'q1', question: 'Long two?', options: ['B1'] }],
      });
      longH1.setSelected('q1', ['A1']);
      longH2.setSelected('q1', ['B1']);
      posted.length = 0;
      longEl1.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      longEl2.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const longReplies = posted.filter(
        (m) =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply',
      ) as Array<{ nonce?: string }>;
      expect(longReplies).toHaveLength(2);
      expect(longReplies[0].nonce).not.toBe(longReplies[1].nonce);
      // Fail longEl1's first attempt, edit selection from A1 -> A2, then host Retry succeeds for A1:
      // Answered view must show A1 (what was actually submitted), not unsent A2!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'failed', nonce: longReplies[0].nonce },
        }),
      );
      longH1.setSelected('q1', ['A2']);
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: longReplies[0].nonce },
        }),
      );
      expect(longEl1.querySelector('.rp-question-answered')?.textContent).toContain('A1');
      expect(longEl1.querySelector('.rp-question-answered')?.textContent).not.toContain('A2');

      // Free-text questions in a multi-question card also render `Skip this question` so the user
      // can skip the free-text prompt and submit their other answers cleanly.
      const mixedEl = document.createElement('div');
      mountRoot.append(mixedEl);
      rp.mountQuestions(mixedEl, {
        id: 'mixed-free-text',
        questions: [
          { id: 'q1', question: 'Pick one', options: ['Opt A', 'Opt B'] },
          { id: 'q2', question: 'Optional free-text rationale?' },
        ],
      });
      const mixedSend = () => mixedEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!;
      expect(mixedEl.querySelectorAll('.rp-question-skip')).toHaveLength(2);
      mixedEl.querySelector<HTMLButtonElement>('.rp-question-option')!.click();
      expect(mixedSend().disabled).toBe(true);
      mixedEl.querySelectorAll<HTMLButtonElement>('.rp-question-skip')[1]!.click();
      // Orphaned pending state (e.g. abandoned consent prompt or app restart) recovers to
      // interactive open state when `river-pilot.ack.sync` reports the nonce is not in flight.
      const readQuestionsStore = () =>
        JSON.parse(localStorage.getItem('rp-questions') ?? '{}') as {
          _rpQuestions?: Record<
            string,
            {
              status?: string;
              explained?: boolean;
              pending?: { nonce?: string };
              recovered?: { nonce?: string; key?: string; action?: string; snapshot?: unknown };
            }
          >;
        };
      localStorage.setItem(
        'rp-questions',
        JSON.stringify({
          _rpQuestions: {
            'orphan-pending-card': {
              fingerprint: JSON.stringify([['q1', 'Orphan recovery?', ['Yes', 'No'], false]]),
              answers: { q1: { selected: ['Yes'], text: '', skipped: false } },
              note: '',
              status: 'open',
              explained: false,
              pending: {
                nonce: 'rp:abandoned:1',
                action: 'send',
                snapshot: {
                  answers: { q1: { selected: ['Yes'], text: '', skipped: false } },
                  note: '',
                },
              },
            },
          },
        }),
      );
      const orphanEl = document.createElement('div');
      mountRoot.append(orphanEl);
      rp.mountQuestions(orphanEl, {
        id: 'orphan-pending-card',
        questions: [{ id: 'q1', question: 'Orphan recovery?', options: ['Yes', 'No'] }],
      });
      expect(orphanEl.querySelector<HTMLButtonElement>('.rp-btn-primary')?.textContent).toBe(
        'Sending…',
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack.sync', activeNonces: [] },
        }),
      );
      expect(orphanEl.querySelector<HTMLButtonElement>('.rp-btn-primary')?.textContent).toBe(
        'Send',
      );
      expect(orphanEl.querySelector<HTMLButtonElement>('.rp-btn-primary')?.disabled).toBe(false);
      // Recovered nonce is persisted in native localStorage so successive remounts reuse the same nonce.
      const recFromOrphan = readQuestionsStore()._rpQuestions?.['orphan-pending-card']?.recovered;
      expect(recFromOrphan?.nonce).toBe('rp:abandoned:1');
      // Active recovered card also reconciles a late `sent` ack for its recovered nonce!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: 'rp:abandoned:1' },
        }),
      );
      expect(orphanEl.querySelector('.rp-question-answered')?.textContent).toContain('Answered');
      localStorage.setItem(
        'rp-questions',
        JSON.stringify({
          _rpQuestions: {
            'orphan-remount-card': {
              fingerprint: JSON.stringify([['q1', 'Orphan recovery?', ['Yes', 'No'], false]]),
              answers: { q1: { selected: ['Yes'], text: '', skipped: false } },
              note: '',
              status: 'open',
              explained: false,
              recovered: { ...recFromOrphan, nonce: 'rp:abandoned-remount:1' },
            },
          },
        }),
      );
      const remountedOrphanEl = document.createElement('div');
      mountRoot.append(remountedOrphanEl);
      rp.mountQuestions(remountedOrphanEl, {
        id: 'orphan-remount-card',
        questions: [{ id: 'q1', question: 'Orphan recovery?', options: ['Yes', 'No'] }],
      });
      posted.length = 0;
      remountedOrphanEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      expect(posted).toContainEqual(
        expect.objectContaining({ type: 'river-pilot.reply', nonce: 'rp:abandoned-remount:1' }),
      );
      // If that retry is rate-limited (`limited`), the card preserves `rp:abandoned-remount:1` for the next retry.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'limited', nonce: 'rp:abandoned-remount:1' },
        }),
      );
      posted.length = 0;
      remountedOrphanEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      expect(posted).toContainEqual(
        expect.objectContaining({ type: 'river-pilot.reply', nonce: 'rp:abandoned-remount:1' }),
      );

      // Successive brief revisions with many retired 24-question decision IDs prune old resolved
      // cards against byte and key/node limits while keeping unresolved retired cards intact.
      const retiredBulk: Record<string, unknown> = {};
      for (let i = 0; i < 10; i += 1) {
        const answers24: Record<string, unknown> = {};
        for (let q = 0; q < 24; q += 1) {
          answers24[`q${q}`] = { selected: ['A'], text: '', skipped: false };
        }
        retiredBulk[`retired-rev-${i}`] = {
          status: 'answered',
          note: 'short',
          answers: answers24,
        };
      }
      retiredBulk['retired-unresolved'] = {
        status: 'open',
        pending: { nonce: 'rpb:still-open:1', action: 'send', snapshot: null },
      };
      localStorage.setItem('rp-questions', JSON.stringify({ _rpQuestions: retiredBulk }));
      const pruneEl = document.createElement('div');
      mountRoot.append(pruneEl);
      const pruneHandle = rp.mountQuestions(pruneEl, {
        id: 'current-rev-card',
        questions: [{ id: 'q1', question: 'Latest revision?', options: ['Ship', 'Hold'] }],
      });
      pruneHandle.setSelected('q1', ['Ship']);
      const prunedStore = readQuestionsStore();
      expect(prunedStore._rpQuestions?.['current-rev-card']).toBeDefined();
      expect(prunedStore._rpQuestions?.['retired-unresolved']).toBeDefined();
      expect(prunedStore._rpQuestions?.['retired-rev-0']).toBeUndefined();
      expect((localStorage.getItem('rp-questions') ?? '').length).toBeLessThan(65_536);
      // Reconciling `river-pilot.ack` for the retired unresolved card clears its pending state
      // so future revisions can prune it instead of retaining it forever.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: 'rpb:still-open:1' },
        }),
      );
      const reconciledRetired = readQuestionsStore();
      expect(reconciledRetired._rpQuestions?.['retired-unresolved']?.pending).toBeUndefined();
      expect(reconciledRetired._rpQuestions?.['retired-unresolved']?.status).toBe('answered');
      // Retired Explain ack sets `explained: true` without marking `status: 'answered'`, and
      // `ack.sync` converts an inactive retired pending entry into `recovered` rather than dropping it.
      localStorage.setItem(
        'rp-questions',
        JSON.stringify({
          _rpQuestions: {
            'retired-explain': {
              status: 'open',
              pending: { nonce: 'rpb:ret-exp:1', action: 'explain', snapshot: null },
            },
            'retired-sync': {
              status: 'open',
              pending: { nonce: 'rpb:ret-sync:1', action: 'send', snapshot: null },
            },
          },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: 'rpb:ret-exp:1' },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack.sync', activeNonces: [] },
        }),
      );
      const afterRetiredSync = readQuestionsStore();
      expect(afterRetiredSync._rpQuestions?.['retired-explain']?.explained).toBe(true);
      expect(afterRetiredSync._rpQuestions?.['retired-explain']?.status).toBe('open');
      expect(afterRetiredSync._rpQuestions?.['retired-sync']?.recovered?.nonce).toBe(
        'rpb:ret-sync:1',
      );
      // A subsequent `sent` ack for that retired `recovered` card transitions it to `answered`
      // and clears `recovered`.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: 'rpb:ret-sync:1' },
        }),
      );
      const afterRetiredRecSent = readQuestionsStore();
      expect(afterRetiredRecSent._rpQuestions?.['retired-sync']?.status).toBe('answered');
      expect(afterRetiredRecSent._rpQuestions?.['retired-sync']?.recovered).toBeUndefined();

      // Long question prompts in a 24-question card auto-omit per-answer `question` strings from
      // `data.answers` when needed so Send stays under 8 KiB instead of becoming permanently unusable.
      const longPromptsEl = document.createElement('div');
      mountRoot.append(longPromptsEl);
      const longQuestions = Array.from({ length: 24 }, (_, idx) => ({
        id: `q${idx + 1}`,
        question: `Long prompt ${idx + 1}: ${'detail '.repeat(60)}`,
        options: ['Yes', 'No'],
      }));
      const longHandle = rp.mountQuestions(longPromptsEl, {
        id: 'many-long-prompts',
        questions: longQuestions,
      });
      for (const q of longQuestions) longHandle.setSelected(q.id, ['Yes']);
      posted.length = 0;
      longPromptsEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const longReply = posted.find(
        (m) =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply',
      ) as { data?: { answers?: Array<{ id: string; selected: string[] }> } } | undefined;
      expect(longReply).toBeDefined();
      expect(JSON.stringify(longReply!.data).length).toBeLessThanOrEqual(8_192);
      expect(longReply!.data?.answers).toHaveLength(24);

      // Failure -> Retry -> remount: a retryable nonce persisted across remount still
      // reconciles to Answered with its submitted snapshot when the retried `sent` ack arrives.
      localStorage.setItem(
        'rp-questions',
        JSON.stringify({
          _rpQuestions: {
            'retry-remount-card': {
              fingerprint: JSON.stringify([
                ['q1', 'Retry remount?', ['Choice A', 'Choice B'], false],
              ]),
              answers: { q1: { selected: ['Choice B'], text: '', skipped: false } },
              note: '',
              status: 'open',
              explained: false,
              retryable: [
                {
                  nonce: 'rp:retried:1',
                  action: 'send',
                  snapshot: {
                    answers: { q1: { selected: ['Choice A'], text: '', skipped: false } },
                    note: 'Original retried note',
                  },
                },
              ],
            },
          },
        }),
      );
      const retryRemountEl = document.createElement('div');
      mountRoot.append(retryRemountEl);
      rp.mountQuestions(retryRemountEl, {
        id: 'retry-remount-card',
        questions: [{ id: 'q1', question: 'Retry remount?', options: ['Choice A', 'Choice B'] }],
      });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: 'rp:retried:1' },
        }),
      );
      expect(retryRemountEl.querySelector('.rp-question-answered')?.textContent).toContain(
        'Choice A',
      );
      expect(retryRemountEl.querySelector('.rp-question-answered')?.textContent).toContain(
        'Original retried note',
      );
      expect(retryRemountEl.querySelector('.rp-question-answered')?.textContent).not.toContain(
        'Choice B',
      );

      // Re-mounting fresh cards hydrates synchronously from native localStorage when fingerprint
      // matches and resets to open when questions/options changed.
      localStorage.setItem(
        'rp-questions',
        JSON.stringify({
          _rpQuestions: {
            'restored-card': {
              fingerprint: JSON.stringify([['q1', 'Confirm?', ['Yes', 'No'], false]]),
              answers: { q1: { selected: ['Yes'], text: '', skipped: false } },
              note: 'Restored note',
              status: 'answered',
              explained: true,
            },
            'changed-card': {
              fingerprint: JSON.stringify([['q1', 'Old question?', ['Yes', 'No'], false]]),
              answers: { q1: { selected: ['Yes'], text: '', skipped: false } },
              note: 'Stale note',
              status: 'answered',
              explained: true,
            },
          },
        }),
      );
      const freshEl = document.createElement('div');
      const changedEl = document.createElement('div');
      mountRoot.append(freshEl, changedEl);
      rp.mountQuestions(freshEl, {
        id: 'restored-card',
        questions: [{ id: 'q1', question: 'Confirm?', options: ['Yes', 'No'] }],
      });
      rp.mountQuestions(changedEl, {
        id: 'changed-card',
        questions: [{ id: 'q1', question: 'New revised question?', options: ['X', 'Y'] }],
      });
      expect(freshEl.querySelector('.rp-question-answered')?.textContent).toContain('Answered');
      expect(freshEl.textContent).toContain('Yes');
      expect(freshEl.textContent).toContain('Restored note');
      expect(changedEl.querySelector('.rp-question-answered')).toBeNull();
      expect(changedEl.querySelector('.rp-question-card')?.textContent).toContain(
        'New revised question?',
      );

      // When native 64 KiB localStorage is exhausted (`QuotaExceededError`), startPending still
      // falls back to in-memory tracking, surfaces a non-blocking draft-state notice, and posts
      // `river-pilot.reply` so the card never becomes permanently unsendable.
      const quotaEl = document.createElement('div');
      mountRoot.append(quotaEl);
      const quotaHandle = rp.mountQuestions(quotaEl, {
        id: 'quota-exhausted-card',
        questions: [{ id: 'q1', question: 'Storage full?', options: ['Ship', 'Hold'] }],
      });
      quotaHandle.setSelected('q1', ['Ship']);
      posted.length = 0;
      const quotaSpy = vi.spyOn(Storage.prototype, 'setItem').mockImplementation((key: string) => {
        if (key === 'rp-questions') {
          throw new DOMException('QuotaExceededError', 'QuotaExceededError');
        }
      });
      try {
        quotaEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      } finally {
        quotaSpy.mockRestore();
      }
      const quotaReply = posted.find(
        (m): m is { type: string; nonce: string; data?: { cardId?: string; cardFp?: string } } =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply',
      );
      expect(quotaReply).toBeDefined();
      expect(quotaReply!.nonce).toMatch(/^rpb:/);
      expect(quotaReply!.data?.cardId).toBe('quota-exhausted-card');
      expect(quotaEl.querySelector('.rp-question-error')?.textContent).toContain(
        'Could not save draft state',
      );
      expect(quotaEl.querySelector<HTMLButtonElement>('.rp-btn-primary')?.disabled).toBe(true);
      window.dispatchEvent(
        new MessageEvent('message', {
          source: window.parent,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: quotaReply!.nonce },
        }),
      );
      expect(quotaEl.querySelector('.rp-question-answered')?.textContent).toContain('Answered');

      // Crash during the 50 ms native localStorage shim flush window: card remounts open with
      // empty localStorage (no trackedNonces), yet host-replayed `sent` ack carrying matching
      // `(cardId, cardAction, cardFp)` transitions it cleanly to Answered (while mismatched cardFp is ignored).
      const lostShimEl = document.createElement('div');
      mountRoot.append(lostShimEl);
      const lostShimHandle = rp.mountQuestions(lostShimEl, {
        id: 'lost-shim-card',
        questions: [{ id: 'q1', question: 'Shim lost flush?', options: ['Proceed', 'Stop'] }],
      });
      lostShimHandle.setSelected('q1', ['Proceed']);
      posted.length = 0;
      lostShimEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const sentMsg = posted.find(
        (m) =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply',
      ) as { data?: { cardFp?: string } } | undefined;
      const expectedCardFp = sentMsg?.data?.cardFp;
      expect(expectedCardFp).toMatch(/^[0-9a-f]{16}$/);
      // Remount a fresh card with a stale persisted draft ('Proceed') simulating a crash during the
      // 50 ms shim flush window after submitting 'Stop': host fallback recovery marks it Answered
      // WITHOUT displaying the stale draft 'Proceed' as the submitted selection.
      localStorage.setItem(
        'rp-questions',
        JSON.stringify({
          _rpQuestions: {
            'lost-shim-recovered': {
              answers: { q1: { selected: ['Proceed'], text: '', skipped: false } },
              note: 'Stale draft note',
              status: 'open',
              explained: false,
            },
          },
        }),
      );
      const recoveredShimEl = document.createElement('div');
      mountRoot.append(recoveredShimEl);
      rp.mountQuestions(recoveredShimEl, {
        id: 'lost-shim-recovered',
        questions: [{ id: 'q1', question: 'Shim lost flush?', options: ['Proceed', 'Stop'] }],
      });
      // Mismatched cardFp must NOT mark it answered.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.ack',
            status: 'sent',
            nonce: 'rpb:unknown-from-crash:1',
            cardId: 'lost-shim-recovered',
            cardAction: 'send',
            cardFp: '0000000000000000',
          },
        }),
      );
      expect(recoveredShimEl.querySelector('.rp-question-answered')).toBeNull();
      // Matching `(cardId, cardFp)` restores Answered with an explicit unavailable-details note
      // instead of falsely displaying stale draft 'Proceed' or 'Stale draft note'.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.ack',
            status: 'sent',
            nonce: 'rpb:unknown-from-crash:1',
            cardId: 'lost-shim-recovered',
            cardAction: 'send',
            cardFp: expectedCardFp,
          },
        }),
      );
      const recoveredSummary = recoveredShimEl.querySelector('.rp-question-answered')?.textContent;
      expect(recoveredSummary).toContain('Answered');
      expect(recoveredSummary).toContain('submitted selection details unavailable after recovery');
      expect(recoveredSummary).not.toContain('Proceed');
      expect(recoveredSummary).not.toContain('Stale draft note');

      // Historical acknowledgements must never overwrite a reopened Edit draft across reload,
      // even after 20+ acknowledged actions (up to the host's 32-ack ledger retention bound).
      recoveredShimEl.querySelector<HTMLButtonElement>('.rp-question-edit')!.click();
      recoveredShimEl.querySelectorAll<HTMLButtonElement>('.rp-question-option')[1]!.click(); // Select 'Stop' as unsent draft
      expect(
        recoveredShimEl
          .querySelectorAll<HTMLButtonElement>('.rp-question-option')[1]
          ?.getAttribute('aria-pressed'),
      ).toBe('true');
      const savedAfterEdit = JSON.parse(localStorage.getItem('rp-questions') ?? '{}');
      const history32 = Array.from({ length: 32 }, (_, idx) => `rpb:hist-${idx + 1}:abc`);
      savedAfterEdit._rpQuestions['reopened-after-edit'] = {
        ...savedAfterEdit._rpQuestions['lost-shim-recovered'],
        appliedNonces: history32,
      };
      localStorage.setItem('rp-questions', JSON.stringify(savedAfterEdit));
      const reloadedAfterEditEl = document.createElement('div');
      mountRoot.append(reloadedAfterEditEl);
      const reloadedHandle = rp.mountQuestions(reloadedAfterEditEl, {
        id: 'reopened-after-edit',
        questions: [{ id: 'q1', question: 'Shim lost flush?', options: ['Proceed', 'Stop'] }],
      });
      // Replay all 32 historical acks (including the oldest, #1): none may overwrite the open draft.
      for (const oldNonce of history32) {
        window.dispatchEvent(
          new MessageEvent('message', {
            source: fakeParent as unknown as MessageEventSource,
            data: {
              type: 'river-pilot.ack',
              status: 'sent',
              nonce: oldNonce,
              cardId: 'reopened-after-edit',
              cardAction: 'send',
              cardFp: expectedCardFp,
            },
          }),
        );
      }
      expect(reloadedAfterEditEl.querySelector('.rp-question-answered')).toBeNull();
      expect(reloadedHandle.getValues().status).toBe('open');
      expect(reloadedHandle.getValues().answers.q1.selected).toEqual(['Stop']);

      // Ignore with 17 near-limit prompts (475 chars each) budgets `cardFp` into the 8 KiB cap
      // so the posted payload never overflows `MAX_PAGE_REPLY_DATA_BYTES`.
      const largeIgnoreEl = document.createElement('div');
      mountRoot.append(largeIgnoreEl);
      rp.mountQuestions(largeIgnoreEl, {
        id: 'large-ignore-card',
        questions: Array.from({ length: 17 }, (_, i) => ({
          id: `q${i + 1}`,
          question: `Q${String(i + 1).padStart(2, '0')}:${'x'.repeat(471)}`,
          options: ['Yes', 'No'],
        })),
      });
      posted.length = 0;
      const ignoreBtns = largeIgnoreEl.querySelectorAll<HTMLButtonElement>('.rp-btn-secondary');
      ignoreBtns[0]!.click();
      const ignoreReply = posted.find(
        (
          m,
        ): m is {
          type: string;
          action?: string;
          data?: { cardFp?: string; questions?: string[] };
        } =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply' &&
          (m as { action?: string }).action === 'ignore',
      );
      expect(ignoreReply).toBeDefined();
      expect(
        new TextEncoder().encode(JSON.stringify(ignoreReply!.data)).length,
      ).toBeLessThanOrEqual(8192);
      expect(ignoreReply!.data?.cardFp).toMatch(/^[0-9a-f]{16}$/);
      expect(ignoreReply!.data?.questions?.length).toBeLessThan(17);
    } finally {
      mountRoot.remove();
      delete (window as unknown as Record<string, unknown>).RiverPilotBrief;
      if (origParent) Object.defineProperty(window, 'parent', origParent);
      else delete (window as unknown as Record<string, unknown>).parent;
    }
  });

  it('reconciles retained host acknowledgements when programmatic cards mount after boot with empty iframe state', () => {
    const progHtml = `<!DOCTYPE html>
<html><head><meta name="river-pilot-state-id" content="prog-only-brief"><title>Programmatic Brief</title></head>
<body><div id="prog-host"></div><script>document.addEventListener('DOMContentLoaded', () => { window.RiverPilotBrief.mountQuestions(document.getElementById('prog-host'), []); });</script></body></html>`;
    const prepared = prepareBriefHtml(progHtml, 'dark', { replies: true });
    const parsedDoc = new DOMParser().parseFromString(prepared, 'text/html');
    const runtimeCode = parsedDoc.head.querySelector('script[data-river-pilot-brief-ui="true"]')?.textContent;
    expect(runtimeCode).toBeTruthy();

    const mountRoot = document.createElement('div');
    document.body.append(mountRoot);
    const posted: unknown[] = [];
    let onParentPost: ((msg: unknown) => void) | null = null;
    const fakeParent = {
      postMessage: (msg: unknown) => {
        posted.push(msg);
        onParentPost?.(msg);
      },
    };
    const origParent = Object.getOwnPropertyDescriptor(window, 'parent');
    Object.defineProperty(window, 'parent', { configurable: true, value: fakeParent });
    const addedMessageListeners: EventListenerOrEventListenerObject[] = [];
    const origAddEventListener = window.addEventListener.bind(window);
    const addListenerSpy = vi
      .spyOn(window, 'addEventListener')
      .mockImplementation((type, listener, options) => {
        if (type === 'message' && listener) addedMessageListeners.push(listener);
        return origAddEventListener(type, listener as EventListenerOrEventListenerObject, options);
      });
    const clearMessageListeners = () => {
      for (const listener of addedMessageListeners.splice(0)) {
        window.removeEventListener('message', listener);
      }
    };

    try {
      localStorage.removeItem('rp-questions');
      delete (window as unknown as Record<string, unknown>).RiverPilotBrief;
      new Function(runtimeCode!)();

      // Session 1: submit a programmatically mounted card to capture the host-retained (nonce, cardFp).
      const rp1 = (
        window as unknown as {
          RiverPilotBrief: {
            mountQuestions: (
              el: Element,
              spec: unknown,
            ) => { setSelected: (qId: string, values: string[]) => void };
          };
        }
      ).RiverPilotBrief;
      const spec = {
        id: 'prog-card',
        questions: [{ id: 'q1', question: 'Ship release?', options: ['Yes', 'No'] }],
      };
      const firstEl = document.createElement('div');
      mountRoot.append(firstEl);
      const firstHandle = rp1.mountQuestions(firstEl, spec);
      firstHandle.setSelected('q1', ['Yes']);
      posted.length = 0;
      firstEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const firstReply = posted.find(
        (m): m is { type: string; nonce: string; data?: { cardFp?: string } } =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.reply',
      );
      expect(firstReply?.nonce).toBeTruthy();
      expect(firstReply?.data?.cardFp).toMatch(/^[0-9a-f]{16}$/);

      // Session 2 (crash recovery): iframe localStorage lost, no declarative [data-rp-questions],
      // only the host retains the completed ack for `prog-card`.
      firstEl.remove();
      clearMessageListeners();
      localStorage.removeItem('rp-questions');
      delete (window as unknown as Record<string, unknown>).RiverPilotBrief;
      posted.length = 0;

      // Boot runs with 0 mounted cards and empty localStorage, so boot skips ack sync.
      new Function(runtimeCode!)();
      expect(
        posted.some(
          (m) =>
            typeof m === 'object' &&
            m !== null &&
            (m as { type?: string }).type === 'river-pilot.ack.sync.request',
        ),
      ).toBe(false);

      // Wire host ack replay when the iframe requests sync after programmatic mount.
      onParentPost = (msg) => {
        if (
          typeof msg === 'object' &&
          msg !== null &&
          (msg as { type?: string }).type === 'river-pilot.ack.sync.request'
        ) {
          window.dispatchEvent(
            new MessageEvent('message', {
              source: fakeParent as unknown as MessageEventSource,
              data: {
                type: 'river-pilot.ack',
                status: 'sent',
                nonce: firstReply!.nonce,
                cardId: 'prog-card',
                cardAction: 'send',
                cardFp: firstReply!.data!.cardFp,
              },
            }),
          );
          window.dispatchEvent(
            new MessageEvent('message', {
              source: fakeParent as unknown as MessageEventSource,
              data: { type: 'river-pilot.ack.sync', activeNonces: [] },
            }),
          );
        }
      };

      // Author mounts the card programmatically after boot (e.g. in a later DOMContentLoaded listener).
      const rp2 = (
        window as unknown as {
          RiverPilotBrief: {
            mountQuestions: (
              el: Element,
              spec: unknown,
            ) => { getValues: () => { status: string } };
          };
        }
      ).RiverPilotBrief;
      const recoveredEl = document.createElement('div');
      mountRoot.append(recoveredEl);
      const recoveredHandle = rp2.mountQuestions(recoveredEl, spec);

      expect(posted).toContainEqual({ type: 'river-pilot.ack.sync.request' });
      expect(recoveredHandle.getValues().status).toBe('answered');
      expect(recoveredEl.querySelector('.rp-question-answered')?.textContent).toContain('Answered');
    } finally {
      onParentPost = null;
      clearMessageListeners();
      addListenerSpy.mockRestore();
      mountRoot.remove();
      localStorage.removeItem('rp-questions');
      delete (window as unknown as Record<string, unknown>).RiverPilotBrief;
      if (origParent) Object.defineProperty(window, 'parent', origParent);
      else delete (window as unknown as Record<string, unknown>).parent;
    }
  });

  it('preserves question-to-option associations in Markdown fallback for partial multi-question markup with shared labels', () => {
    // Two static headings + only Q2's options, shared Yes/No labels: Q1 must emit a complete
    // labeled block after Q2 rather than appending bare bullets under Q2 or dropping shared labels.
    const q1MissingHtml = `<!DOCTYPE html><html><body>
  <section data-rp-questions>
    <p><strong>Ship it?</strong></p>
    <p><strong>Freeze deps?</strong></p>
    <ul><li>Yes</li><li>No</li></ul>
    <script type="application/json">
    {"id":"shared-1","questions":[
      {"id":"q1","question":"Ship it?","options":["Yes","No"]},
      {"id":"q2","question":"Freeze deps?","options":["Yes","No"]}
    ]}
    </script>
  </section>
</body></html>`;
    const q1MissingMd = briefMarkdownFallback({
      title: 'Shared 1',
      summary: 'Q1 missing',
      text: q1MissingHtml,
    });
    expect(q1MissingMd.match(/- Yes/g)?.length).toBe(2);
    expect(q1MissingMd.match(/- No/g)?.length).toBe(2);
    const q2Idx = q1MissingMd.indexOf('Freeze deps?');
    expect(q2Idx).toBeGreaterThan(-1);
    const appendedQ1Idx = q1MissingMd.indexOf('Ship it?', q2Idx);
    expect(appendedQ1Idx).toBeGreaterThan(q2Idx);
    const appendedQ1Block = q1MissingMd.slice(appendedQ1Idx);
    expect(appendedQ1Block).toContain('- Yes');
    expect(appendedQ1Block).toContain('- No');

    // Q1 complete + Q2 heading only, shared Yes/No labels: Q2 must keep its options.
    const q2MissingHtml = `<!DOCTYPE html><html><body>
  <section data-rp-questions>
    <p><strong>Ship it?</strong></p>
    <ul><li>Yes</li><li>No</li></ul>
    <p><strong>Freeze deps?</strong></p>
    <script type="application/json">
    {"id":"shared-2","questions":[
      {"id":"q1","question":"Ship it?","options":["Yes","No"]},
      {"id":"q2","question":"Freeze deps?","options":["Yes","No"]}
    ]}
    </script>
  </section>
</body></html>`;
    const q2MissingMd = briefMarkdownFallback({
      title: 'Shared 2',
      summary: 'Q2 missing',
      text: q2MissingHtml,
    });
    expect(q2MissingMd.match(/Ship it\?/g)?.length).toBe(1);
    expect(q2MissingMd.match(/Freeze deps\?/g)?.length).toBe(1);
    const afterQ2 = q2MissingMd.slice(q2MissingMd.indexOf('Freeze deps?'));
    expect(afterQ2).toContain('- Yes');
    expect(afterQ2).toContain('- No');

    // Q1 with partial static options before Q2 emits a complete labeled block for Q1.
    const partialQ1Html = `<!DOCTYPE html><html><body>
  <section data-rp-questions>
    <p><strong>Rollout mode?</strong></p>
    <ul><li>Canary</li></ul>
    <p><strong>Freeze deps?</strong></p>
    <ul><li>Yes</li><li>No</li></ul>
    <script type="application/json">
    {"id":"shared-3","questions":[
      {"id":"q1","question":"Rollout mode?","options":["Canary","Full rollout"]},
      {"id":"q2","question":"Freeze deps?","options":["Yes","No"]}
    ]}
    </script>
  </section>
</body></html>`;
    const partialQ1Md = briefMarkdownFallback({
      title: 'Shared 3',
      summary: 'Partial Q1',
      text: partialQ1Html,
    });
    const q2Pos = partialQ1Md.indexOf('Freeze deps?');
    expect(q2Pos).toBeGreaterThan(-1);
    const labeledQ1Pos = partialQ1Md.indexOf('Rollout mode?', q2Pos);
    expect(labeledQ1Pos).toBeGreaterThan(q2Pos);
    const labeledQ1Tail = partialQ1Md.slice(labeledQ1Pos);
    expect(labeledQ1Tail).toContain('- Canary');
    expect(labeledQ1Tail).toContain('- Full rollout');
  });

  it('routes gesture-gated Send, Ignore, and Explain replies to the owning thread on its remote host with revocable per-brief consent and nonce-correlated acks', async () => {
    const remoteOwner: Thread = {
      ...owner,
      id: 'remote-owner-thread',
      title: 'Remote Brief Author',
      host: 'vm-mojing',
      cwd: '/remote/repo',
    };
    const unrelatedActive: Thread = {
      ...owner,
      id: 'unrelated-sidebar-thread',
      title: 'Unrelated Local Chat',
      host: undefined,
      cwd: '/local/repo',
    };
    const remoteBrief: Artifact = {
      ...htmlBrief,
      id: 'remote-brief-1',
      threadId: remoteOwner.id,
      title: 'Remote Interactive Brief',
      html: `<!DOCTYPE html><html><head><meta name="river-pilot-state-id" content="remote-dash"><title>Remote</title></head><body><button id="go">Send</button></body></html>`,
      text: '# Remote Interactive Brief',
    };

    setHostsForTest({
      self: { id: 'local-host', name: 'local' },
      hosts: [
        {
          id: 'vm-mojing',
          name: 'vm-mojing',
          state: 'connected',
          daemon: { capabilities: ['page_reply', RICH_HTML_BRIEFS_CAPABILITY] },
        },
      ],
    });

    vi.mocked(workflow).mockImplementation((_threadId, operation, input) => {
      const id = (input as { id?: string } | undefined)?.id;
      if (operation === 'plan' && id === remoteBrief.id) return Promise.resolve({ ...remoteBrief });
      if (operation === 'plans') {
        return Promise.resolve({
          plans: [
            {
              id: remoteBrief.id,
              threadId: remoteBrief.threadId,
              host: remoteOwner.host,
              kind: 'brief',
              title: remoteBrief.title,
              summary: remoteBrief.summary,
              revision: remoteBrief.revision,
              at: remoteBrief.at,
              unread: false,
              archived: false,
            },
          ],
          threads: [remoteOwner, unrelatedActive],
          warps: [warp],
        });
      }
      if (operation === 'set_brief_state') return Promise.resolve({});
      return new Promise(() => {});
    });

    await renderBriefInPane(remoteBrief, {
      richHtmlSetting: true,
      pageReplies: true,
      capabilities: ['page_reply', RICH_HTML_BRIEFS_CAPABILITY],
      activeThread: unrelatedActive,
      threads: [unrelatedActive, remoteOwner],
    });

    // Brief preview never passes workspace cwd/host or enables image reads, and renders NO separate host bar or Always/Never banner.
    expect(openedSessions).toHaveLength(1);
    expect(openedSessions[0].cwd).toBeNull();
    expect(openedSessions[0].host).toBeNull();
    expect(openedSessions[0].allowImages).toBe(false);
    expect(container.querySelector('.brief-decision-card')).toBeNull();
    expect(container.querySelector('.html-preview-permission')).toBeNull();
    expect(container.querySelector('.html-preview-replies-toggle')).toBeNull();

    const iframe = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    expect(iframe).not.toBeNull();
    const acks: unknown[] = [];
    vi.spyOn(iframe.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
      acks.push(msg);
    });
    const session = openedSessions[0].session;

    // 1. Untrusted message without iframe focus / GestureGate is ignored.
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframe.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.reply', text: 'Unsolicited without gesture' },
        }),
      );
    });
    expect(submitOutbox).not.toHaveBeenCalled();

    // 2. First gesture-gated Send asks explicit per-brief consent naming the owning thread
    // (no separate Decision Card docked below the brief). Switching tabs before answering
    // records a `dismissed` ack and syncs `activeNonces: []` on remount so the card never sticks.
    iframe.focus();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframe.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'send',
            nonce: 'rp:abandoned-consent:1',
            text: 'Sent before switching tabs during consent',
          },
        }),
      );
    });
    expect(submitOutbox).not.toHaveBeenCalled();
    expect(container.querySelector('.html-preview-permission')?.textContent).toContain(
      remoteOwner.title,
    );
    await act(async () => root.unmount());
    root = createRoot(container);
    await renderBriefInPane(remoteBrief, {
      richHtmlSetting: true,
      pageReplies: true,
      capabilities: ['page_reply', RICH_HTML_BRIEFS_CAPABILITY],
      activeThread: unrelatedActive,
      threads: [unrelatedActive, remoteOwner],
    });
    const afterConsentSwitchFrame =
      container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const afterConsentSwitchAcks: unknown[] = [];
    vi.spyOn(afterConsentSwitchFrame.contentWindow!, 'postMessage').mockImplementation(
      (msg: unknown) => {
        afterConsentSwitchAcks.push(msg);
      },
    );
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: afterConsentSwitchFrame.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.ack.sync.request' },
        }),
      );
    });
    expect(afterConsentSwitchAcks).toContainEqual({
      type: 'river-pilot.ack',
      status: 'dismissed',
      nonce: 'rp:abandoned-consent:1',
    });
    expect(afterConsentSwitchAcks).toContainEqual({
      type: 'river-pilot.ack.sync',
      activeNonces: [],
    });
    const activeIframe = afterConsentSwitchFrame;
    const activeAcks = afterConsentSwitchAcks;
    const activeSessionId = openedSessions[openedSessions.length - 1].session;

    // Now send again and approve with Always.
    activeIframe.focus();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: activeSessionId, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: activeIframe.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'send',
            nonce: 'rp:remote:1',
            text: 'Approve Schedule C\nAdditional note: Start Tuesday',
            data: { action: 'send', answers: [{ id: 'schedule', selected: ['Schedule C'] }] },
          },
        }),
      );
    });
    expect(submitOutbox).not.toHaveBeenCalled();
    const consentStripe = container.querySelector('.html-preview-permission');
    expect(consentStripe?.textContent).toContain('Allow this brief to send replies to');
    expect(consentStripe?.textContent).toContain(remoteOwner.title);

    // Clicking Always approves this brief, sends to remoteOwner on vm-mojing, echoes nonce,
    // and portals the revocable replies toggle into the document action row.
    const alwaysBtn = [
      ...container.querySelectorAll<HTMLButtonElement>('.html-preview-permission button'),
    ].find((b) => b.textContent === 'Always')!;
    await act(async () => {
      alwaysBtn.click();
    });
    expect(container.querySelector('.html-preview-permission')).toBeNull();
    expect(
      container.querySelector('.document-file-actions .html-preview-replies-toggle'),
    ).not.toBeNull();
    expect(submitOutbox).toHaveBeenCalledTimes(1);
    const [sent] = submitOutbox.mock.calls[0] as unknown as [
      { threadId: string; prompt: string; page?: PageReply },
    ];
    expect(sent.threadId).toBe(remoteOwner.id);
    expect(sent.threadId).not.toBe(unrelatedActive.id);
    expect(sent.page).toMatchObject({
      host: 'vm-mojing',
      path: `brief:${remoteBrief.id}`,
      text: 'Approve Schedule C\nAdditional note: Start Tuesday',
      data: { action: 'send', answers: [{ id: 'schedule', selected: ['Schedule C'] }] },
    });
    expect(activeAcks).toContainEqual({
      type: 'river-pilot.ack',
      status: 'sent',
      nonce: 'rp:remote:1',
    });

    // 3. Subsequent Ignore routes directly to remoteOwner with skipped metadata and echoed nonce.
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: activeSessionId, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: activeIframe.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'ignore',
            nonce: 'rp:remote:2',
            text: 'Ignored: Which schedule?',
          },
        }),
      );
    });
    expect(submitOutbox).toHaveBeenCalledTimes(2);
    const [ignored] = submitOutbox.mock.calls[1] as unknown as [
      { threadId: string; page?: PageReply },
    ];
    expect(ignored.threadId).toBe(remoteOwner.id);
    expect(ignored.page).toMatchObject({
      host: 'vm-mojing',
      path: `brief:${remoteBrief.id}`,
      text: 'Ignored: Which schedule?',
      data: { action: 'ignore', skipped: true },
    });
    expect(activeAcks).toContainEqual({
      type: 'river-pilot.ack',
      status: 'sent',
      nonce: 'rp:remote:2',
    });

    // 4. Subsequent Explain routes a typed PageReply (preventing @thread expansion) to remoteOwner.
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: activeSessionId, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: activeIframe.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.explain',
            nonce: 'rp:remote:3',
            questions: ['Which schedule?', 'Which gates?'],
          },
        }),
      );
    });
    expect(submitOutbox).toHaveBeenCalledTimes(3);
    const [explained] = submitOutbox.mock.calls[2] as unknown as [
      { threadId: string; page?: PageReply },
    ];
    expect(explained.threadId).toBe(remoteOwner.id);
    expect(explained.page?.host).toBe('vm-mojing');
    expect(explained.page?.path).toBe(`brief:${remoteBrief.id}`);
    expect(explained.page?.text).toContain('these questions');
    expect(explained.page?.text).toContain('> Which schedule?');
    expect(explained.page?.text).toContain('> Which gates?');
    expect(explained.page?.data).toEqual({
      action: 'explain',
      questions: ['Which schedule?', 'Which gates?'],
    });
    expect(activeAcks).toContainEqual({
      type: 'river-pilot.ack',
      status: 'sent',
      nonce: 'rp:remote:3',
    });

    // 4b. Delayed submission completing while the brief tab is unmounted (tab switch) replays its
    // nonce-correlated `sent` ack on remount when the brief posts `river-pilot.state.get`.
    let resolveTabSwitchSend!: () => void;
    submitOutbox.mockImplementationOnce(
      () =>
        new Promise<undefined>((resolve) => {
          resolveTabSwitchSend = () => resolve(undefined);
        }),
    );
    activeIframe.focus();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: activeSessionId, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: activeIframe.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'send',
            nonce: 'rp:tab-switch:1',
            text: 'Sent right before tab switch',
          },
        }),
      );
    });
    // Unmount (simulate switching tabs) while submission is still in flight, let it finish
    // while hidden, and simulate a full app restart (clearing in-memory caches) before reopening!
    await act(async () => root.unmount());
    root = createRoot(container);
    await act(async () => {
      resolveTabSwitchSend();
    });
    resetNonceAckCacheForTest();
    // Remount the brief after restart: requesting `river-pilot.state.get` replays the durably persisted
    // `sent` ack before `ack.sync` so the card reconciles to Answered instead of reopening for duplicate sends.
    await renderBriefInPane(remoteBrief, {
      richHtmlSetting: true,
      pageReplies: true,
      capabilities: ['page_reply', RICH_HTML_BRIEFS_CAPABILITY],
      activeThread: unrelatedActive,
      threads: [unrelatedActive, remoteOwner],
    });
    const remountedFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const remountAcks: unknown[] = [];
    vi.spyOn(remountedFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
      remountAcks.push(msg);
    });
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: remountedFrame.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.ack.sync.request' },
        }),
      );
    });
    expect(remountAcks).toContainEqual({
      type: 'river-pilot.ack',
      status: 'sent',
      nonce: 'rp:tab-switch:1',
    });
    const remountSession = openedSessions[openedSessions.length - 1].session;

    // 4c. Crash/restart with an unfinished outbox entry reloaded as `failed` + `unconfirmed: true`
    // (the actual `compose.rs` restart state): preserves the original `nonce -> requestId` mapping,
    // replays `failed`, and retrying with the same nonce reuses the exact original request UUID.
    let capturedCrashId = '';
    submitOutbox.mockImplementationOnce((entry?: { id: string }) => {
      capturedCrashId = entry?.id ?? '';
      return new Promise<undefined>(() => {});
    });
    remountedFrame.focus();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: remountSession, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: remountedFrame.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'send',
            nonce: 'rp:crash-outbox:1',
            text: 'Written to outbox right before crash',
          },
        }),
      );
    });
    expect(capturedCrashId).toBeTruthy();
    await act(async () => root.unmount());
    root = createRoot(container);
    resetNonceAckCacheForTest();
    outboxSnapshotMock.mockReturnValue([
      { item: { id: capturedCrashId }, state: 'failed', unconfirmed: true },
    ]);
    await renderBriefInPane(remoteBrief, {
      richHtmlSetting: true,
      pageReplies: true,
      capabilities: ['page_reply', RICH_HTML_BRIEFS_CAPABILITY],
      activeThread: unrelatedActive,
      threads: [unrelatedActive, remoteOwner],
    });
    const postCrashFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const postCrashAcks: unknown[] = [];
    vi.spyOn(postCrashFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
      postCrashAcks.push(msg);
    });
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: postCrashFrame.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.ack.sync.request' },
        }),
      );
    });
    expect(postCrashAcks).toContainEqual({
      type: 'river-pilot.ack',
      status: 'failed',
      nonce: 'rp:crash-outbox:1',
    });
    // Retrying with the same nonce invokes `retrySubmission(capturedCrashId)` (`compose_retry`)
    // rather than no-oping through `compose_send`, and does not create a duplicate UUID.
    const finalSession = openedSessions[openedSessions.length - 1].session;
    submitOutbox.mockClear();
    retrySubmissionMock.mockClear();
    const nowSpy = vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 65_000);
    try {
      postCrashFrame.focus();
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: finalSession, at: Date.now() });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postCrashFrame.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:crash-outbox:1',
              text: 'Written to outbox right before crash',
            },
          }),
        );
      });
    } finally {
      nowSpy.mockRestore();
    }
    expect(retrySubmissionMock).toHaveBeenCalledWith(capturedCrashId);
    expect(submitOutbox).not.toHaveBeenCalled();
    outboxSnapshotMock.mockReturnValue([]);

    // 4c-2. Crash after delivery (entry already removed from outbox by `compose.rs:828`,
    // present only in the thread's transcript): `transcript_page` reconciliation replays `sent`
    // before `ack.sync` instead of reopening the card for a duplicate send.
    let deliveredCrashId = '';
    submitOutbox.mockImplementationOnce((entry?: { id: string }) => {
      deliveredCrashId = entry?.id ?? '';
      return new Promise<undefined>(() => {});
    });
    const deliveredCrashTime = Date.now() + 130_000;
    const deliveredSpy = vi.spyOn(Date, 'now').mockReturnValue(deliveredCrashTime);
    try {
      postCrashFrame.focus();
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: finalSession, at: deliveredCrashTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postCrashFrame.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:delivered-before-crash:1',
              text: 'Delivered before frontend saw ack',
            },
          }),
        );
      });
      expect(deliveredCrashId).toBeTruthy();
      await act(async () => root.unmount());
      root = createRoot(container);
      resetNonceAckCacheForTest();
      outboxSnapshotMock.mockReturnValue([]);
      const prevInvoke = vi.mocked(invoke).getMockImplementation()!;
      const prevBackend = vi.mocked(backend).getMockImplementation()!;
      // First verify `request_outcomes` returning `queued` (no transcript item yet!) reconciles to `sent`.
      vi.mocked(backend).mockImplementation(async (method, params) => {
        if (method === 'request_outcomes') {
          return { [deliveredCrashId]: 'queued' };
        }
        return prevBackend(method, params);
      });
      try {
        await act(async () => {
          setHostsForTest({
            self: { id: 'local-host', name: 'local' },
            hosts: [
              {
                id: 'vm-mojing',
                name: 'vm-mojing',
                state: 'connected',
                daemon: {
                  capabilities: ['page_reply', 'request_outcomes', RICH_HTML_BRIEFS_CAPABILITY],
                },
              },
            ],
          });
        });
        await renderBriefInPane(remoteBrief, {
          richHtmlSetting: true,
          pageReplies: true,
          capabilities: ['page_reply', 'request_outcomes', RICH_HTML_BRIEFS_CAPABILITY],
          activeThread: unrelatedActive,
          threads: [unrelatedActive, remoteOwner],
        });
        const postDeliveredFrame =
          container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const postDeliveredAcks: unknown[] = [];
        vi.spyOn(postDeliveredFrame.contentWindow!, 'postMessage').mockImplementation(
          (msg: unknown) => {
            postDeliveredAcks.push(msg);
          },
        );
        await act(async () => {
          window.dispatchEvent(
            new MessageEvent('message', {
              source: postDeliveredFrame.contentWindow,
              origin: 'null',
              data: { type: 'river-pilot.ack.sync.request' },
            }),
          );
        });
        expect(postDeliveredAcks).toContainEqual({
          type: 'river-pilot.ack',
          status: 'sent',
          nonce: 'rp:delivered-before-crash:1',
        });

        // Next verify legacy daemons WITHOUT `request_outcomes` recover queued-only replies via
        // `snapshot.queued` even when the item is absent from both local outbox and `transcript_page`.
        await act(async () => root.unmount());
        root = createRoot(container);
        resetNonceAckCacheForTest();
        localStorage.setItem(
          'river-pilot-brief-ack-ledger',
          JSON.stringify({
            acks: {},
            pending: {
              [`${remoteOwner.id}\0vm-mojing\0brief:${remoteBrief.id}`]: [
                {
                  nonce: 'rp:legacy-queued-only:1',
                  requestId: 'legacy-queued-req-1',
                  card: { cardId: 'legacy-card', cardAction: 'send', cardFp: 'abcdef0123456789' },
                },
              ],
            },
          }),
        );
        vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
          if (cmd === 'snapshot') {
            return {
              queued: [{ id: 'legacy-queued-req-1', threadId: remoteOwner.id, state: 'queued' }],
            };
          }
          if (cmd === 'transcript_page') {
            return { items: [], before: null };
          }
          return prevInvoke(cmd, args as Record<string, unknown> | undefined);
        });
        await act(async () => {
          setHostsForTest({
            self: { id: 'local-host', name: 'local' },
            hosts: [
              {
                id: 'vm-mojing',
                name: 'vm-mojing',
                state: 'connected',
                daemon: {
                  capabilities: ['page_reply', RICH_HTML_BRIEFS_CAPABILITY],
                },
              },
            ],
          });
        });
        await renderBriefInPane(remoteBrief, {
          richHtmlSetting: true,
          pageReplies: true,
          capabilities: ['page_reply', RICH_HTML_BRIEFS_CAPABILITY],
          activeThread: unrelatedActive,
          threads: [unrelatedActive, remoteOwner],
        });
        const legacyFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const legacyAcks: unknown[] = [];
        vi.spyOn(legacyFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
          legacyAcks.push(msg);
        });
        await act(async () => {
          window.dispatchEvent(
            new MessageEvent('message', {
              source: legacyFrame.contentWindow,
              origin: 'null',
              data: { type: 'river-pilot.ack.sync.request' },
            }),
          );
        });
        expect(legacyAcks).toContainEqual({
          type: 'river-pilot.ack',
          status: 'sent',
          nonce: 'rp:legacy-queued-only:1',
          cardId: 'legacy-card',
          cardAction: 'send',
          cardFp: 'abcdef0123456789',
        });
      } finally {
        vi.mocked(invoke).mockImplementation(prevInvoke);
        vi.mocked(backend).mockImplementation(prevBackend);
      }
    } finally {
      deliveredSpy.mockRestore();
    }
    const postDeliveredFrameNow =
      container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const postDeliveredSession = openedSessions[openedSessions.length - 1].session;
    const postDeliveredAcksNow: unknown[] = [];
    vi.spyOn(postDeliveredFrameNow.contentWindow!, 'postMessage').mockImplementation(
      (msg: unknown) => {
        postDeliveredAcksNow.push(msg);
      },
    );

    // 4d. Inline retry succeeding clears the host's failed banner for that nonce so the
    // host Retry button cannot re-submit an already-sent reply with a fresh UUID.
    submitOutbox.mockRejectedValueOnce(new Error('transient error'));
    const failTime = Date.now() + 200_000;
    const nowSpy2 = vi.spyOn(Date, 'now').mockReturnValue(failTime);
    try {
      postDeliveredFrameNow.focus();
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: postDeliveredSession, at: failTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postDeliveredFrameNow.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:inline-retry:1',
              text: 'Transient failure then inline retry',
            },
          }),
        );
      });
      expect(container.querySelector('.html-preview-notice[role="alert"]')).not.toBeNull();
      // A second inline failure for the same nonce deduplicates in `failed` (still "1 reply", not 2),
      // and clicking host Retry while outbox reports `saving` does NOT prematurely ack `sent`.
      submitOutbox.mockRejectedValueOnce(new Error('transient error 2'));
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: postDeliveredSession, at: failTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postDeliveredFrameNow.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:inline-retry:1',
              text: 'Transient failure then inline retry',
            },
          }),
        );
      });
      expect(container.querySelector('.html-preview-notice[role="alert"]')?.textContent).toContain(
        '1 reply',
      );
      let rejectRetrySave!: (err: Error) => void;
      submitOutbox.mockImplementationOnce((entry?: { id: string }) => {
        outboxSnapshotMock.mockReturnValue([{ item: { id: entry?.id ?? '' }, state: 'saving' }]);
        return new Promise<undefined>((_resolve, reject) => {
          rejectRetrySave = reject;
        });
      });
      postDeliveredAcksNow.length = 0;
      await act(async () => {
        container
          .querySelector<HTMLButtonElement>('.html-preview-notice[role="alert"] button.link')!
          .click();
      });
      expect(postDeliveredAcksNow).not.toContainEqual(
        expect.objectContaining({ status: 'sent', nonce: 'rp:inline-retry:1' }),
      );
      outboxSnapshotMock.mockReturnValue([]);
      await act(async () => {
        rejectRetrySave(new Error('save failed'));
      });
      expect(postDeliveredAcksNow).toContainEqual({
        type: 'river-pilot.ack',
        status: 'failed',
        nonce: 'rp:inline-retry:1',
      });
      // Inline retry with the same nonce succeeds: failed banner disappears and duplicate send is blocked.
      submitOutbox.mockResolvedValueOnce(undefined);
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: postDeliveredSession, at: failTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postDeliveredFrameNow.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:inline-retry:1',
              text: 'Transient failure then inline retry',
            },
          }),
        );
      });
      expect(container.querySelector('.html-preview-notice[role="alert"]')).toBeNull();
      // A subsequent attempt with the already-sent nonce + identical payload never calls submitOutbox again.
      submitOutbox.mockClear();
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: postDeliveredSession, at: failTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postDeliveredFrameNow.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:inline-retry:1',
              text: 'Transient failure then inline retry',
            },
          }),
        );
      });
      expect(submitOutbox).not.toHaveBeenCalled();

      // Reusing the same nonce with a DIFFERENT payload (e.g. a later revision) submits normally.
      submitOutbox.mockResolvedValueOnce(undefined);
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: postDeliveredSession, at: failTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postDeliveredFrameNow.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:inline-retry:1',
              text: 'Brand new reply text reusing constant nonce',
            },
          }),
        );
      });
      expect(submitOutbox).toHaveBeenCalledTimes(1);
      // Ledger stores only fixed-size 32-hex-char payload digests (never raw reply text/data).
      const ledgerRaw = localStorage.getItem('river-pilot-brief-ack-ledger') ?? '';
      expect(ledgerRaw).not.toContain('Brand new reply text reusing constant nonce');
      expect(ledgerRaw).toMatch(/"payloadKey":"[0-9a-f]{32}"/);

      // 4e. Failure -> retry -> remount while retry is still in flight must NOT replay the
      // obsolete `failed` ack over the active retry (`activeNonces` contains the retry nonce).
      const retryTime = failTime + 65_000;
      nowSpy2.mockReturnValue(retryTime);
      submitOutbox.mockRejectedValueOnce(new Error('first try failed'));
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: postDeliveredSession, at: retryTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postDeliveredFrameNow.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:retry-inflight:1',
              text: 'Fail then retry before unmount',
            },
          }),
        );
      });
      let resolveInFlightRetry!: () => void;
      submitOutbox.mockImplementationOnce(
        () =>
          new Promise<undefined>((resolve) => {
            resolveInFlightRetry = () => resolve(undefined);
          }),
      );
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: postDeliveredSession, at: retryTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: postDeliveredFrameNow.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rp:retry-inflight:1',
              text: 'Fail then retry before unmount',
            },
          }),
        );
      });
      // Toggle theme (`light` -> `dark`, changing rendered HTML hash) AND remount while retry is in flight:
      // the rebuilt frame still receives `activeNonces` and the live `sent` ack without reopening!
      await act(async () => {
        document.documentElement.dataset.theme = 'dark';
      });
      await act(async () => root.unmount());
      root = createRoot(container);
      await renderBriefInPane(remoteBrief, {
        richHtmlSetting: true,
        pageReplies: true,
        capabilities: ['page_reply', RICH_HTML_BRIEFS_CAPABILITY],
        activeThread: unrelatedActive,
        threads: [unrelatedActive, remoteOwner],
      });
      const retryInFlightFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
      const retryInFlightAcks: unknown[] = [];
      vi.spyOn(retryInFlightFrame.contentWindow!, 'postMessage').mockImplementation(
        (msg: unknown) => {
          retryInFlightAcks.push(msg);
        },
      );
      await act(async () => {
        window.dispatchEvent(
          new MessageEvent('message', {
            source: retryInFlightFrame.contentWindow,
            origin: 'null',
            data: { type: 'river-pilot.ack.sync.request' },
          }),
        );
      });
      expect(retryInFlightAcks).not.toContainEqual({
        type: 'river-pilot.ack',
        status: 'failed',
        nonce: 'rp:retry-inflight:1',
      });
      await act(async () => {
        resolveInFlightRetry();
      });
      expect(retryInFlightAcks).toContainEqual({
        type: 'river-pilot.ack',
        status: 'sent',
        nonce: 'rp:retry-inflight:1',
      });

      // 4g. If storage refuses to persist the ack ledger before submission (disabled / quota),
      // `send()` falls back to an in-memory request ID so built-in cards stay sendable and
      // in-session retries still reuse the same request ID.
      const ledgerFailSpy = vi
        .spyOn(Storage.prototype, 'setItem')
        .mockImplementation((key: string) => {
          if (key === 'river-pilot-brief-ack-ledger') throw new Error('quota exceeded');
        });
      submitOutbox.mockClear();
      submitOutbox.mockRejectedValueOnce(new Error('transient under quota'));
      const ledgerFailAcks: unknown[] = [];
      vi.spyOn(retryInFlightFrame.contentWindow!, 'postMessage').mockImplementation(
        (msg: unknown) => {
          ledgerFailAcks.push(msg);
        },
      );
      const ledgerFailSession = openedSessions[openedSessions.length - 1].session;
      try {
        retryInFlightFrame.focus();
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: ledgerFailSession, at: retryTime });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: retryInFlightFrame.contentWindow,
              origin: 'null',
              data: {
                type: 'river-pilot.reply',
                action: 'send',
                nonce: 'rpb:storage-fail:1',
                text: 'Should still submit with in-memory request id',
              },
            }),
          );
        });
        expect(submitOutbox).toHaveBeenCalledTimes(1);
        const firstQuotaId = (submitOutbox.mock.calls[0]?.[0] as { id?: string } | undefined)?.id;
        expect(typeof firstQuotaId).toBe('string');
        expect(ledgerFailAcks).toContainEqual({
          type: 'river-pilot.ack',
          status: 'failed',
          nonce: 'rpb:storage-fail:1',
        });
        const retryQuotaTime = retryTime + 5_000;
        nowSpy2.mockReturnValue(retryQuotaTime);
        retryInFlightFrame.focus();
        await act(async () => {
          deliverPagePreview({
            kind: 'interact',
            session: ledgerFailSession,
            at: retryQuotaTime,
          });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: retryInFlightFrame.contentWindow,
              origin: 'null',
              data: {
                type: 'river-pilot.reply',
                action: 'send',
                nonce: 'rpb:storage-fail:1',
                text: 'Should still submit with in-memory request id',
              },
            }),
          );
        });
        expect(submitOutbox).toHaveBeenCalledTimes(2);
        expect((submitOutbox.mock.calls[1]?.[0] as { id?: string } | undefined)?.id).toBe(
          firstQuotaId,
        );
        expect(ledgerFailAcks).toContainEqual({
          type: 'river-pilot.ack',
          status: 'sent',
          nonce: 'rpb:storage-fail:1',
        });
      } finally {
        ledgerFailSpy.mockRestore();
      }

      // 4g-2. Host Retry succeeds for a failed built-in card (`rpb:` nonce).
      const hostRetryTime = retryTime + 65_000;
      nowSpy2.mockReturnValue(hostRetryTime);
      submitOutbox.mockRejectedValueOnce(new Error('transient rpb error'));
      retryInFlightFrame.focus();
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: ledgerFailSession, at: hostRetryTime });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: retryInFlightFrame.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rpb:host-retry:1',
              text: 'Built-in card reply retried via host button',
            },
          }),
        );
      });
      submitOutbox.mockClear();
      submitOutbox.mockResolvedValueOnce(undefined);
      const rpbRetryAcks: unknown[] = [];
      vi.spyOn(retryInFlightFrame.contentWindow!, 'postMessage').mockImplementation(
        (msg: unknown) => {
          rpbRetryAcks.push(msg);
        },
      );
      await act(async () => {
        container
          .querySelector<HTMLButtonElement>('.html-preview-notice[role="alert"] button.link')!
          .click();
      });
      expect(submitOutbox).toHaveBeenCalledTimes(1);
      expect(rpbRetryAcks).toContainEqual({
        type: 'river-pilot.ack',
        status: 'sent',
        nonce: 'rpb:host-retry:1',
      });

      // 4h. If a gesture expired (e.g. holding click/Space > 1.5s before release) so GestureGate
      // discards the message, the host acks `failed` after GESTURE_REPORT_WAIT_MS so the card unlocks.
      submitOutbox.mockClear();
      vi.useFakeTimers();
      try {
        const expiredAcks: unknown[] = [];
        vi.spyOn(retryInFlightFrame.contentWindow!, 'postMessage').mockImplementation(
          (msg: unknown) => {
            expiredAcks.push(msg);
          },
        );
        retryInFlightFrame.focus();
        await act(async () => {
          window.dispatchEvent(
            new MessageEvent('message', {
              source: retryInFlightFrame.contentWindow,
              origin: 'null',
              data: {
                type: 'river-pilot.reply',
                action: 'send',
                nonce: 'rp:expired-gesture:1',
                text: 'Held mouse button too long',
              },
            }),
          );
        });
        expect(submitOutbox).not.toHaveBeenCalled();
        await act(async () => {
          vi.advanceTimersByTime(850);
        });
        expect(expiredAcks).toContainEqual({
          type: 'river-pilot.ack',
          status: 'failed',
          nonce: 'rp:expired-gesture:1',
        });
      } finally {
        vi.useRealTimers();
      }

      const afterExpiredTime = hostRetryTime + 1_000;
      nowSpy2.mockReturnValue(afterExpiredTime);
      const activePostRetryFrame =
        container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
      const activePostRetrySession = openedSessions[openedSessions.length - 1].session;
      const activePostRetryAcks: unknown[] = [];
      vi.spyOn(activePostRetryFrame.contentWindow!, 'postMessage').mockImplementation(
        (msg: unknown) => {
          activePostRetryAcks.push(msg);
        },
      );

      // 5. Clicking the header toggle revokes permission (`Never`), and replies are ignored with dismissed ack.
      const toggleBtn = container.querySelector<HTMLButtonElement>(
        '.document-file-actions .html-preview-replies-toggle',
      )!;
      await act(async () => {
        toggleBtn.click();
      });
      submitOutbox.mockClear();
      activePostRetryAcks.length = 0;
      activePostRetryFrame.focus();
      await act(async () => {
        deliverPagePreview({
          kind: 'interact',
          session: activePostRetrySession,
          at: afterExpiredTime,
        });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: activePostRetryFrame.contentWindow,
            origin: 'null',
            data: { type: 'river-pilot.reply', nonce: 'rp:remote:4', text: 'Blocked after revoke' },
          }),
        );
      });
      expect(submitOutbox).not.toHaveBeenCalled();
      expect(activePostRetryAcks).toContainEqual({
        type: 'river-pilot.ack',
        status: 'dismissed',
        nonce: 'rp:remote:4',
      });
      // Re-allow before testing capability loss.
      await act(async () => {
        toggleBtn.click();
      });

      // 6. When the owning remote host lacks `page_reply`, replies are refused and acked as failed with nonce.
      submitOutbox.mockClear();
      activePostRetryAcks.length = 0;
      await act(async () => {
        setHostsForTest({
          self: { id: 'local-host', name: 'local' },
          hosts: [
            {
              id: 'vm-mojing',
              name: 'vm-mojing',
              state: 'connected',
              daemon: { capabilities: [RICH_HTML_BRIEFS_CAPABILITY] },
            },
          ],
        });
      });
      activePostRetryFrame.focus();
      await act(async () => {
        deliverPagePreview({
          kind: 'interact',
          session: activePostRetrySession,
          at: afterExpiredTime,
        });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: activePostRetryFrame.contentWindow,
            origin: 'null',
            data: { type: 'river-pilot.reply', nonce: 'rp:remote:5', text: 'Should not send' },
          }),
        );
      });
      expect(submitOutbox).not.toHaveBeenCalled();
      expect(activePostRetryAcks).toContainEqual({
        type: 'river-pilot.ack',
        status: 'failed',
        nonce: 'rp:remote:5',
      });
    } finally {
      nowSpy2.mockRestore();
    }
    expect(container.textContent).toContain('cannot take page replies yet');

    // 7. Deleting the thread clears ledger entries and tombstones late unmount/async callbacks.
    deleteThreadNonceAcks(remoteOwner.id);
    await act(async () => root.unmount());
    root = createRoot(container);
    expect(localStorage.getItem('river-pilot-brief-ack-ledger') ?? '').not.toContain(
      remoteOwner.id,
    );
  });

  it('scopes native localStorage per persisted brief across update_brief revisions, isolates across briefs, and disables storage and replies on unsaved drafts', async () => {
    const rev1: Artifact = {
      ...htmlBrief,
      id: 'stateful-brief-1',
      revision: 1,
      html: `<!DOCTYPE html><html><head><title>KPI v1</title></head><body>v1</body></html>`,
      text: '# KPI v1',
    };
    const rev2: Artifact = {
      ...rev1,
      revision: 2,
      html: `<!DOCTYPE html><html><head><title>KPI v2</title></head><body>v2</body></html>`,
      text: '# KPI v2',
    };
    const otherBrief: Artifact = {
      ...rev1,
      id: 'stateful-brief-2',
      title: 'Other Brief',
    };
    const commands: { current: EditorCommands | null } = { current: null };

    // 1. Mount rev1: opens with native `storage` scoped to `(host, owner.id, brief:stateful-brief-1)`
    // and omits the conflicting `<meta>` CSP so `page_preview.rs`'s exact-path `connect-src` works.
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <PlanPane
            thread={owner}
            plan={rev1}
            pageReplies={true}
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
    const rev1Open = openedSessions[openedSessions.length - 1];
    expect(rev1Open.allowImages).toBe(false);
    expect(rev1Open.storage).toEqual({
      host: null,
      threadId: owner.id,
      canonicalPath: 'brief:stateful-brief-1',
    });
    expect(rev1Open.html).not.toContain('http-equiv="Content-Security-Policy"');

    // 2. `update_brief` arrives (rev2, same briefId): keeps the exact same storage scope.
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <PlanPane
            thread={owner}
            plan={rev2}
            pageReplies={true}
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
    const rev2Open = openedSessions[openedSessions.length - 1];
    expect(rev2Open.storage).toEqual(rev1Open.storage);

    // 3. Reopening with pageReplies OFF still keeps native storage enabled, while replies stay blocked.
    await act(async () => root.unmount());
    root = createRoot(container);
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <PlanPane
            thread={owner}
            plan={rev2}
            pageReplies={false}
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
    const restartedOpen = openedSessions[openedSessions.length - 1];
    expect(restartedOpen.storage).toEqual(rev1Open.storage);
    const iframeRestarted = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    iframeRestarted.focus();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: restartedOpen.session, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframeRestarted.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.reply', text: 'Ignored while pageReplies OFF' },
        }),
      );
    });
    expect(submitOutbox).not.toHaveBeenCalled();

    // 4. Different brief ID gets a distinct isolated storage scope.
    await act(async () => root.unmount());
    root = createRoot(container);
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <PlanPane
            thread={owner}
            plan={otherBrief}
            pageReplies={true}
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
    expect(openedSessions[openedSessions.length - 1].storage).toEqual({
      host: null,
      threadId: owner.id,
      canonicalPath: 'brief:stateful-brief-2',
    });

    // 5. Unsaved edits of a saved brief (Source -> edit -> Rendered without saving)
    // omit `storage` and keep replies disabled so draft scripts cannot touch saved storage.
    await act(async () => root.unmount());
    root = createRoot(container);
    submitOutbox.mockClear();
    const viewActionsDiv = document.createElement('div');
    container.append(viewActionsDiv);
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <PlanPane
            thread={owner}
            plan={rev2}
            pageReplies={true}
            view={vi.fn()}
            openPalette={vi.fn()}
            saved={vi.fn()}
            trashed={vi.fn()}
            commands={commands}
            viewActions={viewActionsDiv}
            changed={vi.fn()}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    const sourceToggle = [...viewActionsDiv.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent === 'Source',
    )!;
    await act(async () => {
      sourceToggle.click();
    });
    const sourceArea = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Brief HTML"]',
    )!;
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    await act(async () => {
      setter.call(
        sourceArea,
        `<!DOCTYPE html><html><head><title>Unsaved Edit</title></head><body>draft</body></html>`,
      );
      sourceArea.dispatchEvent(new Event('input', { bubbles: true }));
    });
    const renderedToggle = [...viewActionsDiv.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent === 'Rendered',
    )!;
    await act(async () => {
      renderedToggle.click();
    });
    const editedDraftOpen = openedSessions[openedSessions.length - 1];
    expect(editedDraftOpen.storage).toBeUndefined();
    expect(editedDraftOpen.html).toContain('http-equiv="Content-Security-Policy"');
    const editedDraftFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    editedDraftFrame.focus();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: editedDraftOpen.session, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: editedDraftFrame.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.reply', text: 'Should not send on unsaved edit' },
        }),
      );
    });
    expect(submitOutbox).not.toHaveBeenCalled();

    // Discarding the unsaved edit restores the saved brief's storage scope!
    const discardCmd = commands.current!.actions.find((item) => item.label === 'Discard changes')!;
    await act(async () => {
      discardCmd.run();
    });
    expect(openedSessions[openedSessions.length - 1].storage).toEqual(rev1Open.storage);
    viewActionsDiv.remove();

    // 6. Unsaved ID-less draft omits `storage` and keeps replies disabled.
    await act(async () => root.unmount());
    root = createRoot(container);
    submitOutbox.mockClear();
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <RichHtmlBrief
            html={rev1.html!}
            title="Unsaved Draft"
            pageReplies={true}
            replyTarget={{ threadId: owner.id, locked: false }}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    const draftOpen = openedSessions[openedSessions.length - 1];
    expect(draftOpen.storage).toBeUndefined();
    const draftFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    draftFrame.focus();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: draftOpen.session, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: draftFrame.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.reply', text: 'Should be ignored on draft' },
        }),
      );
    });
    expect(submitOutbox).not.toHaveBeenCalled();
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
    expect(container.textContent).toContain(
      'Let HTML previews and Rich HTML briefs reply to threads',
    );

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
