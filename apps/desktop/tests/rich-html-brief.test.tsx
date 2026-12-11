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
import { setComposeHosts } from '../src/composerDrafts';
import { clearPageGrants } from '../src/pageBridge';
import { deleteThreadNonceAcks, resetNonceAckCacheForTest } from '../src/HtmlPreview';
import { loadOutbox } from '../src/outbox';
import { deliverPagePreview } from '../src/pagePreview';
import { patchBriefSummary, rememberSavedPlan } from '../src/planStore';
import { RecordPane } from '../src/RecordPane';
import { RichHtmlBrief } from '../src/RichHtmlBrief';
import {
  briefReferenceMatches,
  buildDecisionSyncEntries,
  extractBriefCardDescriptors,
  extractBriefExplicitDecisionIds,
  formatUnmatchedBriefReply,
  matchBriefSubmissionToOpenNeeds,
  matchOptionLabel,
  normalizeQuestionText,
} from '../src/briefDecisions';
import {
  BRIEF_HTML_CSP,
  briefMarkdownFallback,
  isHtmlBrief,
  prepareBriefHtml,
  RICH_HTML_BRIEFS_CAPABILITY,
} from '../src/briefHtml';
import { peerThreadsStore, rowsStore } from '../src/rows';
import { Settings } from '../src/Settings';
import {
  defaultConfig,
  type Artifact,
  type NeedsHuman,
  type PageReply,
  type Thread,
  type Warp,
} from '../src/types';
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
const viewToggles = () => [
  ...container.querySelectorAll<HTMLButtonElement>('button.document-view-toggle'),
];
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

  it('wraps a long preformatted line unless the author styles preformatted text', () => {
    const line = `kubectl logs ${'deployment/api-server-'.repeat(14)}--tail=200`;
    // The prepared page's own stylesheets, in its order, applied to its <pre>.
    const shown = (authorCss: string) => {
      const page = new DOMParser().parseFromString(
        prepareBriefHtml(
          `<!DOCTYPE html><html><head><style>${authorCss}</style></head><body><pre id="cmd">${line}</pre></body></html>`,
          'light',
        ),
        'text/html',
      );
      const sheets = [...page.head.querySelectorAll('style')].map((sheet) => sheet.cloneNode(true));
      const pre = page.getElementById('cmd')!.cloneNode(true) as HTMLElement;
      document.head.append(...sheets);
      document.body.append(pre);
      try {
        const { whiteSpace, overflowWrap } = getComputedStyle(pre);
        return { whiteSpace, overflowWrap, text: pre.textContent };
      } finally {
        for (const sheet of sheets) sheet.parentNode?.removeChild(sheet);
        pre.remove();
      }
    };

    expect(shown('h1 { font-size: 28px; }')).toEqual({
      whiteSpace: 'pre-wrap',
      overflowWrap: 'anywhere',
      text: line,
    });
    expect(shown('pre { white-space: pre; overflow-x: auto; }').whiteSpace).toBe('pre');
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

    // One Preview/Editor toggle in the brief's bar, offering the editor.
    expect(viewToggles().map((b) => b.textContent)).toEqual(['Editor']);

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

    // Switching to the editor unmounts iframe and shows raw HTML source editor.
    await act(async () => {
      viewToggles()[0].click();
    });
    expect(container.querySelector('iframe.html-preview')).toBeNull();
    const editor = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Brief HTML"]',
    );
    expect(editor).not.toBeNull();
    expect(editor?.value).toContain('<!DOCTYPE html>');

    // Temporarily editing/breaking the doctype in Source keeps the editor mounted
    // and keeps the view toggle without flipping mid-typing.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(editor!, 'temporary partial edit');
      editor!.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(container.querySelector('textarea[aria-label="Brief HTML"]')).toBe(editor);
    expect(viewToggles().map((b) => b.textContent)).toEqual(['Preview']);

    // Restore HTML source, then switch back to Preview.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(editor!, SAMPLE_HTML_BRIEF);
      editor!.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => {
      viewToggles()[0].click();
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

    await act(async () => {
      viewToggles()[0].click();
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

      // The editor still reveals the full HTML document on Windows.
      expect(viewToggles().map((b) => b.textContent)).toEqual(['Editor']);
      await act(async () => {
        viewToggles()[0].click();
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
    await act(async () => {
      viewToggles()[0].click();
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
    await act(async () => {
      viewToggles()[0].click();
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

  it('keeps recoveredHtml unresolved while editing and preserves edits typed during delayed recovery saves', async () => {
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

      // Switch to the editor and type: nothing saves, so recoveredHtml stays.
      await act(async () => {
        viewToggles()[0].click();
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
      const editorBtn = [...viewToggles()].find((b) => b.textContent === 'Editor')!;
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
    const editorBtn = [...viewToggles()].find((b) => b.textContent === 'Editor')!;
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
    // Returning to Preview shows the restored HTML iframe, not the discarded Markdown draft.
    await act(async () => {
      viewToggles()[0].click();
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
    expect(viewToggles().map((b) => b.textContent)).toEqual(['Editor']);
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
    const runtimeCode = parsedDoc.head.querySelector(
      'script[data-river-pilot-brief-ui="true"]',
    )?.textContent;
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
            mountQuestions: (el: Element, spec: unknown) => { getValues: () => { status: string } };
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
    expect(container.querySelector('.brief-bar-view .html-preview-replies-toggle')).not.toBeNull();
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
        '.brief-bar-view .html-preview-replies-toggle',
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
      (b) => b.textContent === 'Editor',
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
      (b) => b.textContent === 'Preview',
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

describe('Two-way linking between Needs-you decision cards and interactive HTML briefs', () => {
  const BRIEF_UUID = 'a1b2c3d4-5678-4abc-9def-0123456789ab';

  function makeDecisionNeed(overrides: Partial<NeedsHuman> = {}): NeedsHuman {
    return {
      id: `decision:${owner.id}:q-item-1`,
      kind: 'decision',
      declaredKind: 'decision',
      dismissed: false,
      version: 'q-item-1',
      title: '[Storage][decision][P1] Which rollout mode should we use?',
      url: `thread:${owner.id}`,
      threadId: owner.id,
      threadTitle: owner.title,
      since: '2026-12-08T22:00:00Z',
      itemId: 'q-item-1',
      questionId: 'q-item-1',
      context: `Full trade-offs in brief:${BRIEF_UUID.slice(0, 8)} before we cut over.`,
      question: {
        id: 'q-item-1',
        threadId: owner.id,
        kind: 'question',
        state: 'pending',
        text: '[Storage][decision][P1] Which rollout mode should we use?',
        request: {
          id: 'q-item-1',
          question: true,
          blocking: false,
          questions: [
            {
              id: 'q-field-1',
              question: '[Storage][decision][P1] Which rollout mode should we use?',
              options: [
                'A (Recommended — lowest risk): Canary rollout',
                'B: Full cutover now',
              ],
              multiple: false,
              recommendation: 'A (Recommended — lowest risk): Canary rollout',
            },
          ],
        },
      },
      ...overrides,
    };
  }

  it('normalizes [Lane][type][Pn] prefixes, brief:<prefix> references, and Option A vs A (Recommended) labels', () => {
    expect(briefReferenceMatches(`See brief:${BRIEF_UUID}`, BRIEF_UUID)).toBe(true);
    expect(briefReferenceMatches(`See brief:${BRIEF_UUID.slice(0, 8)} for details`, BRIEF_UUID)).toBe(
      true,
    );
    expect(briefReferenceMatches('See brief:a1b2c3d (too short)', BRIEF_UUID)).toBe(false);
    expect(normalizeQuestionText('[Storage][decision][P1] Pick a rollout mode?')).toBe(
      'pick a rollout mode?',
    );
    expect(
      matchOptionLabel('Option A: Canary rollout', [
        'A (Recommended — lowest risk): Canary rollout',
        'B: Full cutover now',
      ]),
    ).toBe('A (Recommended — lowest risk): Canary rollout');
    expect(
      matchOptionLabel('A (Recommended — lowest risk): Canary rollout', [
        'Option A: Canary rollout',
        'Option B: Full cutover now',
      ]),
    ).toBe('Option A: Canary rollout');
    // Conflicting descriptive bodies, semantic qualifiers, and descriptive multi-word names
    // (like "Python 3" vs "Ruby 3") must NEVER match!
    expect(matchOptionLabel('A: Do not deploy', ['A: Deploy', 'B: Cancel'])).toBe(undefined);
    expect(
      matchOptionLabel('A: Deploy (staging only)', ['A: Deploy (production)', 'B: Cancel']),
    ).toBe(undefined);
    expect(
      matchOptionLabel('Deploy (staging only)', ['Deploy (production)', 'Cancel']),
    ).toBe(undefined);
    expect(matchOptionLabel('Python 3', ['Ruby 3', 'Ruby 2'])).toBe(undefined);
    // Standalone choice codes without descriptive body still match cleanly:
    expect(matchOptionLabel('A', ['A (Recommended): Canary rollout', 'B: Full cutover'])).toBe(
      'A (Recommended): Canary rollout',
    );
    // Anonymous card ID indexing matches runtime DOM order even after an empty skipped section:
    const skippedFirstHtml = `<!DOCTYPE html><html><body>
      <section data-rp-questions><script type="application/json">{"questions":[]}</script></section>
      <section data-rp-questions><script type="application/json">{"questions":[{"id":"q1","question":"Proceed?","options":["Yes","No"]}]}</script></section>
    </body></html>`;
    expect(extractBriefCardDescriptors(skippedFirstHtml)[0]?.cardId).toBe('card-2');

    // Ordinary English sentences starting with "A " are not misclassified as prefix "A".
    expect(matchOptionLabel('A simple fix', ['Option A: Complex path', 'Option B: Other'])).toBe(
      undefined,
    );

    // Multilingual structural matching (no English-word dependency) + citation markers.
    expect(
      matchOptionLabel('选项 A（推荐）：Canary rollout', [
        'Option A: Canary rollout',
        'Option B: Full cutover now',
      ]),
    ).toBe('Option A: Canary rollout');
    expect(
      matchOptionLabel('Option A: Canary rollout \uE200cite\uE202turn0search0\uE201', [
        'A (Recommended — lowest risk): Canary rollout',
        'B: Full cutover now',
      ]),
    ).toBe('A (Recommended — lowest risk): Canary rollout');

    // Unrelated Yes/No open decision on the same thread must NOT match by option list alone.
    const unrelatedYesNo = makeDecisionNeed({
      id: `decision:${owner.id}:q-unrelated-yn`,
      questionId: 'q-unrelated-yn',
      title: 'Delete the old bucket?',
      context: 'Unrelated cleanup task',
      question: {
        ...makeDecisionNeed().question!,
        id: 'q-unrelated-yn',
        text: 'Delete the old bucket?',
        request: {
          id: 'q-unrelated-yn',
          question: true,
          blocking: false,
          questions: [
            {
              id: 'qf-yn',
              question: 'Delete the old bucket?',
              options: ['Yes', 'No'],
            },
          ],
        },
      },
    });
    const unrelatedMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 1,
        answers: [
          {
            id: 'deploy',
            question: 'Proceed with deploy?',
            options: ['Yes', 'No'],
            selected: ['Yes'],
          },
        ],
      },
      [unrelatedYesNo],
    );
    expect(unrelatedMatch?.matchedCount).toBe(0);
    expect(unrelatedMatch?.unmatched).toHaveLength(1);

    // Multi-question ask_question items must NOT match a single brief question and silently skip the rest.
    const multiQNeed = makeDecisionNeed({
      id: `decision:${owner.id}:q-multi`,
      questionId: 'q-multi',
      question: {
        ...makeDecisionNeed().question!,
        id: 'q-multi',
        request: {
          id: 'q-multi',
          question: true,
          blocking: false,
          questions: [
            {
              id: 'mq-1',
              question: 'Which rollout mode should we use?',
              options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
            },
            {
              id: 'mq-2',
              question: 'Notify stakeholders?',
              options: ['Yes', 'No'],
            },
          ],
        },
      },
    });
    const multiQMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 1,
        answers: [
          {
            id: 'mode',
            question: 'Which rollout mode should we use?',
            options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
            selected: ['Option A: Canary rollout'],
          },
        ],
      },
      [multiQNeed],
    );
    expect(multiQMatch?.matchedCount).toBe(0);
    expect(buildDecisionSyncEntries(BRIEF_UUID, owner.id, [multiQNeed])).toEqual([]);

    // Ambiguous option-only matches (two Yes/No decisions referencing the same brief)
    // must be rejected, and exact question-text matches on later questions must reserve
    // their decision BEFORE weaker option-only passes run.
    const briefYesNo1 = makeDecisionNeed({
      id: `decision:${owner.id}:brief-yn-1`,
      questionId: 'brief-yn-1',
      title: 'Enable shadow traffic?',
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'brief-yn-1',
        text: 'Enable shadow traffic?',
        request: {
          id: 'brief-yn-1',
          question: true,
          blocking: false,
          questions: [
            { id: 'byn-1', question: 'Enable shadow traffic?', options: ['Yes', 'No'] },
          ],
        },
      },
    });
    const briefYesNo2 = makeDecisionNeed({
      id: `decision:${owner.id}:brief-yn-2`,
      questionId: 'brief-yn-2',
      title: 'Freeze migrations?',
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'brief-yn-2',
        text: 'Freeze migrations?',
        request: {
          id: 'brief-yn-2',
          question: true,
          blocking: false,
          questions: [
            { id: 'byn-2', question: 'Freeze migrations?', options: ['Yes', 'No'] },
          ],
        },
      },
    });
    // Paraphrased q1 must NOT steal briefYesNo2 from q2 (which matches briefYesNo2 by text);
    // once q2 reserves briefYesNo2, q1 uniquely matches briefYesNo1 by options.
    const reservedMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 2,
        answers: [
          { id: 'q1', question: 'Turn on shadow mode?', options: ['Yes', 'No'], selected: ['No'] },
          { id: 'q2', question: 'Freeze migrations?', options: ['Yes', 'No'], selected: ['Yes'] },
        ],
      },
      [briefYesNo2, briefYesNo1],
    );
    expect(reservedMatch?.matchedCount).toBe(2);
    expect(reservedMatch?.resolutions.find((r) => r.briefQuestionId === 'q2')).toMatchObject({
      kind: 'answer',
      questionItemId: 'brief-yn-2',
      answers: { 'byn-2': { selected: ['Yes'], text: '' } },
    });
    expect(reservedMatch?.resolutions.find((r) => r.briefQuestionId === 'q1')).toMatchObject({
      kind: 'answer',
      questionItemId: 'brief-yn-1',
      answers: { 'byn-1': { selected: ['No'], text: '' } },
    });
    // When both Yes/No decisions remain ambiguous for a single paraphrased question, leave unresolved.
    const ambiguousMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 2,
        answers: [
          { id: 'q1', question: 'Paraphrased question?', options: ['Yes', 'No'], selected: ['Yes'] },
        ],
      },
      [briefYesNo1, briefYesNo2],
    );
    expect(ambiguousMatch?.matchedCount).toBe(0);
    expect(ambiguousMatch?.unmatched).toHaveLength(1);

    // A same-thread decision whose url/context never mentions `brief:<id>` (and is not
    // explicitly referenced by ID) is excluded from sync and never auto-matched by text alone.
    const unlinkedSameText = makeDecisionNeed({
      id: `decision:${owner.id}:q-other-lane`,
      questionId: 'q-other-lane',
      title: 'Which rollout mode should we use?',
      context: 'Produced by an unrelated lane without referencing this brief',
    });
    expect(buildDecisionSyncEntries(BRIEF_UUID, owner.id, [unlinkedSameText])).toEqual([]);
    expect(
      buildDecisionSyncEntries(
        BRIEF_UUID,
        owner.id,
        [unlinkedSameText],
        new Map(),
        new Set([unlinkedSameText.id]),
      ),
    ).toHaveLength(1);
    const unlinkedTextMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 1,
        answers: [
          {
            id: 'mode',
            question: 'Which rollout mode should we use?',
            options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
            selected: ['Option A: Canary rollout'],
          },
        ],
      },
      [unlinkedSameText],
    );
    expect(unlinkedTextMatch?.matchedCount).toBe(0);
    expect(unlinkedTextMatch?.unmatched).toHaveLength(1);

    // Multi-card brief: separate "Deploy release?" (Yes/No) and "Include appendix?" (Yes/No)
    // cards with one open brief-referencing "Deploy release?" decision. Submitting the appendix
    // card must NOT match the deploy decision by options because global matching reserves it
    // for the deploy card!
    const multiCardBriefHtml = `<!DOCTYPE html><html><body>
      <section data-rp-questions>
        <script type="application/json">
        {"id":"card-deploy","questions":[{"id":"deploy","question":"Deploy release?","options":["Yes","No"]}]}
        </script>
      </section>
      <section data-rp-questions>
        <script type="application/json">
        {"id":"card-appendix","questions":[{"id":"appendix","question":"Include appendix?","options":["Yes","No"]}]}
        </script>
      </section>
    </body></html>`;
    const deployDecision = makeDecisionNeed({
      id: `decision:${owner.id}:deploy-yn`,
      questionId: 'deploy-yn',
      title: 'Deploy release?',
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'deploy-yn',
        text: 'Deploy release?',
        request: {
          id: 'deploy-yn',
          question: true,
          blocking: false,
          questions: [{ id: 'dq-1', question: 'Deploy release?', options: ['Yes', 'No'] }],
        },
      },
    });
    const multiCards = extractBriefCardDescriptors(multiCardBriefHtml);
    const appendixMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'card-appendix',
        briefQuestionCount: 2,
        answers: [
          { id: 'appendix', question: 'Include appendix?', options: ['Yes', 'No'], selected: ['Yes'] },
        ],
      },
      [deployDecision],
      new Map(),
      undefined,
      multiCards,
    );
    expect(appendixMatch?.matchedCount).toBe(0);
    expect(appendixMatch?.unmatched.map((q) => q.id)).toEqual(['appendix']);
    // Submitting the deploy card itself DOES match the deploy decision cleanly.
    const deployMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'card-deploy',
        briefQuestionCount: 2,
        answers: [
          { id: 'deploy', question: 'Deploy release?', options: ['Yes', 'No'], selected: ['Yes'] },
        ],
      },
      [deployDecision],
      new Map(),
      undefined,
      multiCards,
    );
    expect(deployMatch?.matchedCount).toBe(1);
    expect(deployMatch?.resolutions[0]).toMatchObject({
      kind: 'answer',
      questionItemId: 'deploy-yn',
    });

    // Anonymous `<section data-rp-questions>` card (no JSON `id`) with a >160-char question:
    // `extractBriefCardDescriptors` derives `card-1` identically to `briefHtml.ts` so the card
    // never reserves its own native decision as a sibling when the submitted question text is truncated.
    const longQ = `Should we migrate the distributed checkpoint compaction worker to the new tiered storage engine across all clusters before the quarterly freeze? ${'details '.repeat(12)}`;
    const anonLongHtml = `<!DOCTYPE html><html><body>
      <section data-rp-questions>
        <script type="application/json">
        {"questions":[{"id":"q1","question":${JSON.stringify(longQ)},"options":["Migrate now","Wait"]}]}
        </script>
      </section>
    </body></html>`;
    const longDecision = makeDecisionNeed({
      id: `decision:${owner.id}:long-q`,
      questionId: 'long-q',
      title: longQ,
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'long-q',
        text: longQ,
        request: {
          id: 'long-q',
          question: true,
          blocking: false,
          questions: [{ id: 'lq-1', question: longQ, options: ['Migrate now', 'Wait'] }],
        },
      },
    });
    const anonCards = extractBriefCardDescriptors(anonLongHtml);
    expect(anonCards[0]?.cardId).toBe('card-1');
    const longMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'card-1',
        briefQuestionCount: 1,
        answers: [
          {
            id: 'q1',
            question: `${longQ.slice(0, 159)}…`,
            options: ['Migrate now', 'Wait'],
            selected: ['Migrate now'],
          },
        ],
      },
      [longDecision],
      new Map(),
      undefined,
      anonCards,
    );
    expect(longMatch?.matchedCount).toBe(1);
    expect(longMatch?.resolutions[0]).toMatchObject({ kind: 'answer', questionItemId: 'long-q' });

    // A card with TWO >160-char Yes/No questions and NO explicit IDs recovers full question
    // text from `briefCards` descriptors so both match their exact native decisions!
    const longYesNo1 = `Should we enable multi-region active-active replication for all checkpoint metadata tables across both primary and failover clusters before the next maintenance window? (${'alpha '.repeat(8)})`;
    const longYesNo2 = `Should we enable multi-region active-active replication for all checkpoint metadata tables across both primary and failover clusters before the next maintenance window? (${'beta '.repeat(8)})`;
    const twoLongHtml = `<!DOCTYPE html><html><body>
      <section data-rp-questions>
        <script type="application/json">
        {"id":"two-long","questions":[
          {"id":"q1","question":${JSON.stringify(longYesNo1)},"options":["Yes","No"]},
          {"id":"q2","question":${JSON.stringify(longYesNo2)},"options":["Yes","No"]}
        ]}
        </script>
      </section>
    </body></html>`;
    const longYnNeed1 = makeDecisionNeed({
      id: `decision:${owner.id}:long-yn-1`,
      questionId: 'long-yn-1',
      title: longYesNo1,
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'long-yn-1',
        text: longYesNo1,
        request: {
          id: 'long-yn-1',
          question: true,
          blocking: false,
          questions: [{ id: 'lyn-1', question: longYesNo1, options: ['Yes', 'No'] }],
        },
      },
    });
    const longYnNeed2 = makeDecisionNeed({
      id: `decision:${owner.id}:long-yn-2`,
      questionId: 'long-yn-2',
      title: longYesNo2,
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'long-yn-2',
        text: longYesNo2,
        request: {
          id: 'long-yn-2',
          question: true,
          blocking: false,
          questions: [{ id: 'lyn-2', question: longYesNo2, options: ['Yes', 'No'] }],
        },
      },
    });
    const twoLongMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'two-long',
        briefQuestionCount: 2,
        answers: [
          { id: 'q1', question: `${longYesNo1.slice(0, 159)}…`, options: ['Yes', 'No'], selected: ['Yes'] },
          { id: 'q2', question: `${longYesNo2.slice(0, 159)}…`, options: ['Yes', 'No'], selected: ['No'] },
        ],
      },
      [longYnNeed1, longYnNeed2],
      new Map(),
      undefined,
      extractBriefCardDescriptors(twoLongHtml),
    );
    expect(twoLongMatch?.matchedCount).toBe(2);
    expect(twoLongMatch?.resolutions.find((r) => r.briefQuestionId === 'q1')).toMatchObject({
      questionItemId: 'long-yn-1',
    });
    expect(twoLongMatch?.resolutions.find((r) => r.briefQuestionId === 'q2')).toMatchObject({
      questionItemId: 'long-yn-2',
    });

    // Retrying when all linked questions were already skipped/completed (`completedQuestionIds`)
    // MUST still preserve `unattachedNote` so an unsent note is retried instead of discarded.
    const retrySkippedWithNote = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 1,
        answers: [
          {
            id: 'mode',
            question: 'Which rollout mode should we use?',
            selected: [],
            skipped: true,
          },
        ],
        note: 'Need benchmark numbers before deciding',
      },
      [],
      new Map(),
      new Set(['mode']),
    );
    expect(retrySkippedWithNote?.skippedCompletedCount).toBe(1);
    expect(retrySkippedWithNote?.unattachedNote).toBe('Need benchmark numbers before deciding');

    // Mixed completion + unsent note: Q1 was already answered via Needs you (`selected: ['Yes']`),
    // Q2 was skipped natively, and the note save failed. Retrying with both questions in
    // `completedQuestionIds` MUST still preserve `unattachedNote`!
    const retryMixedAnsweredAndSkippedWithNote = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 2,
        answers: [
          { id: 'q1', question: 'First?', selected: ['Yes'], skipped: false },
          { id: 'q2', question: 'Second?', selected: [], skipped: true },
        ],
        note: 'Explaining why Q2 was skipped',
      },
      [],
      new Map(),
      new Set(['q1', 'q2']),
    );
    expect(retryMixedAnsweredAndSkippedWithNote?.skippedCompletedCount).toBe(2);
    expect(retryMixedAnsweredAndSkippedWithNote?.unattachedNote).toBe(
      'Explaining why Q2 was skipped',
    );

    // Multiple selections mapped to a single-select native decision preserve every extra
    // choice in `text` instead of silently dropping choices after the first!
    const multiToSingleMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 1,
        answers: [
          {
            id: 'mode',
            question: 'Which rollout mode should we use?',
            options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
            selected: ['Option A: Canary rollout', 'Option B: Full cutover now'],
          },
        ],
      },
      [makeDecisionNeed()],
    );
    expect(multiToSingleMatch?.resolutions[0]).toMatchObject({
      kind: 'answer',
      answers: {
        'q-field-1': {
          selected: ['A (Recommended — lowest risk): Canary rollout'],
          text: 'B: Full cutover now',
        },
      },
    });

    // A question using a native question ID directly as `q.id` (with no `brief:` reference)
    // is included in `extractBriefExplicitDecisionIds` so sync covers it symmetrically.
    const qidOnlyHtml = `<!DOCTYPE html><html><body>
      <section data-rp-questions>
        <script type="application/json">
        {"id":"qid-card","questions":[{"id":"q-direct-id","question":"Confirm?","options":["Yes","No"]}]}
        </script>
      </section>
    </body></html>`;
    const qidOnlyIds = extractBriefExplicitDecisionIds(qidOnlyHtml);
    expect(qidOnlyIds.has('q-direct-id')).toBe(true);
    expect(
      buildDecisionSyncEntries(
        BRIEF_UUID,
        owner.id,
        [
          makeDecisionNeed({
            id: `decision:${owner.id}:q-direct-id`,
            questionId: 'q-direct-id',
            itemId: 'q-direct-id',
            context: 'No brief reference',
            question: { ...makeDecisionNeed().question!, id: 'q-direct-id' },
          }),
        ],
        new Map(),
        qidOnlyIds,
      ),
    ).toHaveLength(1);

    // Explicit `q.id` targeting a resolved decision A must NOT fall through to match open decision B!
    const resolvedTargetA = makeDecisionNeed({
      id: `decision:${owner.id}:resolved-a`,
      questionId: 'q-resolved-a',
      resolved: true,
      resolution: 'answered',
      question: undefined,
      answer: { selected: ['Yes'], text: '' },
    });
    const otherOpenB = makeDecisionNeed({
      id: `decision:${owner.id}:open-b`,
      questionId: 'q-open-b',
      title: 'Other decision?',
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'q-open-b',
        request: {
          id: 'q-open-b',
          question: true,
          blocking: false,
          questions: [{ id: 'qb-1', question: 'Other decision?', options: ['Yes', 'No'] }],
        },
      },
    });
    const qidBindingNoFallback = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 1,
        answers: [{ id: 'q-resolved-a', question: 'Old question?', options: ['Yes', 'No'], selected: ['No'] }],
      },
      [resolvedTargetA, otherOpenB],
    );
    expect(qidBindingNoFallback?.matchedCount).toBe(0);
    expect(qidBindingNoFallback?.unmatched.map((q) => q.id)).toEqual(['q-resolved-a']);

    // Unseen programmatic sibling (`briefQuestionCount: 2` with no sibling descriptor) disables
    // heuristic text matching so card B cannot steal a decision explicitly reserved by programmatic card A!
    const unseenSiblingMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'card-b',
        briefQuestionCount: 2,
        answers: [
          {
            id: 'q1',
            question: 'Which rollout mode should we use?',
            options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
            selected: ['Option A: Canary rollout'],
          },
        ],
      },
      [makeDecisionNeed()],
    );
    expect(unseenSiblingMatch?.matchedCount).toBe(0);

    // Reconstructed mixed replies enforce MAX_PAGE_REPLY_TEXT_CHARS (2000) and byte bounds
    // even when 13+ unlinked questions have long 160-character labels.
    const manyUnlinked = Array.from({ length: 14 }, (_, idx) => ({
      id: `u${idx + 1}`,
      question: `Question ${idx + 1} ${'x'.repeat(150)}`,
      selected: [`Choice ${idx + 1} ${'y'.repeat(60)}`],
      text: '',
      skipped: false,
    }));
    const boundedMixed = formatUnmatchedBriefReply('send', {
      resolutions: [],
      unmatched: manyUnlinked,
      matchedCount: 1,
      skippedCompletedCount: 0,
      totalCount: 15,
      note: 'Final summary note',
      unattachedNote: '',
      cardId: 'big-mixed',
    });
    expect([...boundedMixed.text].length).toBeLessThanOrEqual(2000);
    expect(new TextEncoder().encode(boundedMixed.text).length).toBeLessThanOrEqual(4096);
    expect(new TextEncoder().encode(JSON.stringify(boundedMixed.data)).length).toBeLessThanOrEqual(
      8192,
    );

    // When all linked questions are skipped on Send but the user entered an Additional note,
    // `unattachedNote` preserves the note so the host delivers it instead of silently dropping it.
    const skippedWithNote = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 1,
        answers: [
          {
            id: 'mode',
            question: 'Which rollout mode should we use?',
            selected: [],
            skipped: true,
          },
        ],
        note: 'Need benchmark numbers before deciding',
      },
      [makeDecisionNeed()],
    );
    expect(skippedWithNote?.matchedCount).toBe(1);
    expect(skippedWithNote?.unmatched).toHaveLength(0);
    expect(skippedWithNote?.unattachedNote).toBe('Need benchmark numbers before deciding');
    const noteReply = formatUnmatchedBriefReply('send', skippedWithNote!);
    expect(noteReply.text).toBe('Need benchmark numbers before deciding');

    // Agent withdrawal (`request.skipReason` with synthetic skipped answer)
    // emits explicit `withdrawn` (never `skipped` / `answered`) so open cards stay open
    // while stale optimistic tokens invalidate cleanly.
    const withdrawnNeed = makeDecisionNeed({
      id: `decision:${owner.id}:withdrawn-1`,
      questionId: 'withdrawn-1',
      question: {
        ...makeDecisionNeed().question!,
        id: 'withdrawn-1',
        state: 'resolved',
        request: {
          id: 'withdrawn-1',
          question: true,
          blocking: false,
          skipReason: 'Needs you: resolved_by_thread',
          questions: [
            {
              id: 'qw-1',
              question: 'Which rollout mode should we use?',
              options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
              answer: { selected: [], text: '', skipped: true },
            },
          ],
        },
      },
    });
    expect(buildDecisionSyncEntries(BRIEF_UUID, owner.id, [withdrawnNeed])).toEqual([
      expect.objectContaining({ needId: withdrawnNeed.id, state: 'withdrawn' }),
    ]);

    // Active decision with optimistic held answer (no resolvedAt) MUST sort ahead of
    // historical resolved decisions with the same normalized question text!
    const oldResolvedDeploy = makeDecisionNeed({
      id: `decision:${owner.id}:deploy-old`,
      questionId: 'q-deploy-old',
      title: 'Deploy?',
      context: `See brief:${BRIEF_UUID}`,
      resolved: true,
      resolvedAt: '2026-12-08T20:00:00Z',
      resolution: 'answered',
      question: undefined,
      answer: { selected: ['No'], text: 'Old answer' },
    });
    const activeDeployWithHeld = makeDecisionNeed({
      id: `decision:${owner.id}:deploy-new`,
      questionId: 'q-deploy-new',
      title: '[P1] Deploy?',
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'q-deploy-new',
        request: {
          id: 'q-deploy-new',
          question: true,
          blocking: false,
          questions: [{ id: 'qd-new', question: '[P1] Deploy?', options: ['Yes', 'No'] }],
        },
      },
    });
    const syncedOrder = buildDecisionSyncEntries(
      BRIEF_UUID,
      owner.id,
      [oldResolvedDeploy, activeDeployWithHeld],
      new Map([['q-deploy-new', { 'qd-new': { selected: ['Yes'], text: 'Pending answer' } }]]),
    );
    expect(syncedOrder[0]).toMatchObject({
      needId: activeDeployWithHeld.id,
      state: 'answered',
      answer: { selected: ['Yes'], text: 'Pending answer' },
    });

    // Two separate sections with the SAME normalized question text and ONE matching decision:
    // submitting section 2 must NOT ambiguously match the single decision!
    const dupTextHtml = `<!DOCTYPE html><html><body>
      <section data-rp-questions>
        <script type="application/json">
        {"id":"sec-1","questions":[{"id":"q1","question":"Deploy release?","options":["Yes","No"]}]}
        </script>
      </section>
      <section data-rp-questions>
        <script type="application/json">
        {"id":"sec-2","questions":[{"id":"q1","question":"Deploy release?","options":["Yes","No"]}]}
        </script>
      </section>
    </body></html>`;
    const dupTextMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'sec-2',
        briefQuestionCount: 2,
        answers: [
          { id: 'q1', question: 'Deploy release?', options: ['Yes', 'No'], selected: ['No'] },
        ],
      },
      [deployDecision],
      new Map(),
      undefined,
      extractBriefCardDescriptors(dupTextHtml),
    );
    expect(dupTextMatch?.matchedCount).toBe(0);

    // Two Yes/No sections: A matches an already-answered decision by text, B matches an
    // open decision by options (different wording). Submitting B must reserve A against
    // its resolved decision so B uniquely matches its open decision!
    const sectionABHtml = `<!DOCTYPE html><html><body>
      <section data-rp-questions>
        <script type="application/json">
        {"id":"sec-a","questions":[{"id":"qa","question":"Deploy release?","options":["Yes","No"]}]}
        </script>
      </section>
      <section data-rp-questions>
        <script type="application/json">
        {"id":"sec-b","questions":[{"id":"qb","question":"Different brief wording?","options":["Yes","No"]}]}
        </script>
      </section>
    </body></html>`;
    const resolvedA = makeDecisionNeed({
      id: `decision:${owner.id}:resolved-sec-a`,
      questionId: 'q-sec-a',
      title: 'Deploy release?',
      context: `See brief:${BRIEF_UUID}`,
      resolved: true,
      resolvedAt: '2026-12-08T21:00:00Z',
      resolution: 'answered',
      question: undefined,
      declaration: {
        kind: 'decision',
        title: 'Deploy release?',
        question: 'Deploy release?',
        context: `See brief:${BRIEF_UUID}`,
        options: ['Yes', 'No'],
      },
      answer: { selected: ['Yes'], text: '' },
    });
    const openB = makeDecisionNeed({
      id: `decision:${owner.id}:open-sec-b`,
      questionId: 'q-sec-b',
      title: 'Native card wording for B?',
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'q-sec-b',
        request: {
          id: 'q-sec-b',
          question: true,
          blocking: false,
          questions: [{ id: 'qbf-1', question: 'Native card wording for B?', options: ['Yes', 'No'] }],
        },
      },
    });
    const secBMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'sec-b',
        briefQuestionCount: 2,
        answers: [{ id: 'qb', question: 'Different brief wording?', options: ['Yes', 'No'], selected: ['No'] }],
      },
      [resolvedA, openB],
      new Map(),
      undefined,
      extractBriefCardDescriptors(sectionABHtml),
    );
    expect(secBMatch?.matchedCount).toBe(1);
    expect(secBMatch?.resolutions[0]).toMatchObject({ kind: 'answer', questionItemId: 'q-sec-b' });

    // Same when section A's decision has an answer awaiting delivery in `heldAnswers`:
    // section A still reserves its held decision so section B uniquely matches `openB`!
    const heldA = makeDecisionNeed({
      id: `decision:${owner.id}:held-sec-a`,
      questionId: 'q-held-sec-a',
      title: 'Deploy release?',
      context: `See brief:${BRIEF_UUID}`,
      question: {
        ...makeDecisionNeed().question!,
        id: 'q-held-sec-a',
        request: {
          id: 'q-held-sec-a',
          question: true,
          blocking: false,
          questions: [{ id: 'qha-1', question: 'Deploy release?', options: ['Yes', 'No'] }],
        },
      },
    });
    const secBWithHeldAMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'sec-b',
        briefQuestionCount: 2,
        answers: [{ id: 'qb', question: 'Different brief wording?', options: ['Yes', 'No'], selected: ['No'] }],
      },
      [heldA, openB],
      new Map([['q-held-sec-a', { 'qha-1': { selected: ['Yes'], text: '' } }]]),
      undefined,
      extractBriefCardDescriptors(sectionABHtml),
    );
    expect(secBWithHeldAMatch?.matchedCount).toBe(1);
    expect(secBWithHeldAMatch?.resolutions[0]).toMatchObject({
      kind: 'answer',
      questionItemId: 'q-sec-b',
    });

    // Editing an already-resolved card ("Deploy release?") when another open Yes/No decision
    // references the same brief MUST keep the submitted question bound to its resolved decision
    // and NOT fall through to answer the other open decision by options or singleton fallback!
    const editResolvedMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'sec-a',
        briefQuestionCount: 1,
        answers: [{ id: 'qa', question: 'Deploy release?', options: ['Yes', 'No'], selected: ['No'] }],
      },
      [resolvedA, openB],
    );
    expect(editResolvedMatch?.matchedCount).toBe(0);
    expect(editResolvedMatch?.unmatched.map((q) => q.id)).toEqual(['qa']);

    // Same when decision A was withdrawn (`resolved_by_thread`): submitting A's question
    // must NOT fall through to answer another open Yes/No decision referencing the brief!
    const withdrawnA: NeedsHuman = {
      ...resolvedA,
      resolution: 'resolved_by_thread',
      answer: undefined,
    };
    const withdrawnNoFallback = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        cardId: 'sec-a',
        briefQuestionCount: 1,
        answers: [{ id: 'qa', question: 'Deploy release?', options: ['Yes', 'No'], selected: ['Yes'] }],
      },
      [withdrawnA, openB],
    );
    expect(withdrawnNoFallback?.matchedCount).toBe(0);
    expect(withdrawnNoFallback?.unmatched.map((q) => q.id)).toEqual(['qa']);

    // Explicit decision IDs are strictly binding: if a question declares an explicit
    // `decisionId`/`needId`/`questionId` whose target is already resolved/absent, it must
    // NEVER fall through to heuristically match another open brief-referencing card!
    const staleExplicitMatch = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        briefQuestionCount: 1,
        answers: [
          {
            id: 'mode',
            needId: `decision:${owner.id}:already-resolved-id`,
            question: 'Which rollout mode should we use?',
            options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
            selected: ['Option A: Canary rollout'],
          },
        ],
      },
      [makeDecisionNeed()],
    );
    expect(staleExplicitMatch?.matchedCount).toBe(0);
    expect(staleExplicitMatch?.unmatched).toHaveLength(1);

    // Explicit `questionId` / `needId` matching takes precedence even when wording differs.
    const explicitNeed = makeDecisionNeed({
      context: 'Unrelated context',
      title: 'Completely different headline',
      question: {
        ...makeDecisionNeed().question!,
        request: {
          id: 'q-item-1',
          question: true,
          blocking: false,
          questions: [
            {
              id: 'q-field-1',
              question: 'Completely different headline',
              options: ['Alpha', 'Beta'],
            },
          ],
        },
      },
    });
    const matched = matchBriefSubmissionToOpenNeeds(
      BRIEF_UUID,
      owner.id,
      'send',
      {
        action: 'send',
        decisionId: explicitNeed.id,
        answers: [{ id: 'choice', question: 'Brief wording', selected: ['Alpha'] }],
        note: 'Ship tonight',
      },
      [explicitNeed],
    );
    expect(matched?.matchedCount).toBe(1);
    expect(matched?.unmatched).toHaveLength(0);
    expect(matched?.resolutions[0]).toMatchObject({
      kind: 'answer',
      questionItemId: 'q-item-1',
      answers: { 'q-field-1': { selected: ['Alpha'], text: 'Ship tonight' } },
    });
  });

  it('Direction 1: answering, ignoring, or dismissing on a Decision Card updates an open brief live and hydrates an unopened brief with choice + note', async () => {
    const decisionBriefHtml = `<!DOCTYPE html>
<html><head><title>Rollout Decision</title></head>
<body>
  <section data-rp-questions>
    <script type="application/json">
    {
      "id": "rollout-decision",
      "questions": [
        {
          "id": "mode",
          "question": "Which rollout mode should we use?",
          "options": ["Option A: Canary rollout", "Option B: Full cutover now"],
          "recommendation": "Option A: Canary rollout"
        }
      ]
    }
    </script>
  </section>
</body></html>`;

    const openNeed = makeDecisionNeed();
    const resolvedNeed: NeedsHuman = {
      ...openNeed,
      resolved: true,
      resolvedAt: '2026-12-08T22:10:00Z',
      resolution: 'answered',
      question: undefined,
      declaration: {
        kind: 'decision',
        title: openNeed.title,
        question: '[Storage][decision][P1] Which rollout mode should we use?',
        context: openNeed.context,
        options: ['A (Recommended — lowest risk): Canary rollout', 'B: Full cutover now'],
      },
      answer: {
        selected: ['A (Recommended — lowest risk): Canary rollout'],
        text: 'Monitor p99 for 30m first',
      },
    };

    // 1a. Host side (`RichHtmlBrief` -> `HtmlPreview`): pushes `river-pilot.decisions.sync`
    // live when a linked `NeedsHuman` changes, and hydrates an unopened brief from `resolved_decisions`.
    const postedToFrame: unknown[] = [];
    vi.mocked(workflow).mockImplementation((_tid, op) => {
      if (op === 'resolved_decisions') return Promise.resolve([resolvedNeed]);
      return new Promise(() => {});
    });

    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <RichHtmlBrief
            briefId={BRIEF_UUID}
            html={decisionBriefHtml}
            title="Rollout Decision"
            pageReplies={true}
            replyTarget={{ threadId: owner.id, locked: false }}
            needsHuman={[openNeed]}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    const iframe = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    vi.spyOn(iframe.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
      postedToFrame.push(msg);
    });

    // Simulate iframe boot requesting sync -> receives `river-pilot.decisions.sync`.
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframe.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.ack.sync.request' },
        }),
      );
    });
    const initialSync = postedToFrame.find(
      (m): m is { type: string; decisions: Array<{ state: string; referencesBrief: boolean }> } =>
        typeof m === 'object' &&
        m !== null &&
        (m as { type?: string }).type === 'river-pilot.decisions.sync',
    );
    expect(initialSync).toBeDefined();
    expect(initialSync!.decisions[0]).toMatchObject({
      state: 'open',
      referencesBrief: true,
    });

    // User answers the Decision Card on Needs you -> openNeed leaves `needsHuman`,
    // `resolved_decisions` returns `resolvedNeed` -> open brief receives live `answered` sync!
    postedToFrame.length = 0;
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <RichHtmlBrief
            briefId={BRIEF_UUID}
            html={decisionBriefHtml}
            title="Rollout Decision"
            pageReplies={true}
            replyTarget={{ threadId: owner.id, locked: false }}
            needsHuman={[]}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    const liveAnsweredSync = postedToFrame.find(
      (
        m,
      ): m is {
        type: string;
        decisions: Array<{
          state: string;
          answer?: { selected: string[]; text: string };
        }>;
      } =>
        typeof m === 'object' &&
        m !== null &&
        (m as { type?: string }).type === 'river-pilot.decisions.sync',
    );
    expect(liveAnsweredSync).toBeDefined();
    expect(liveAnsweredSync!.decisions[0]).toMatchObject({
      state: 'answered',
      answer: {
        selected: ['A (Recommended — lowest risk): Canary rollout'],
        text: 'Monitor p99 for 30m first',
      },
    });

    // Live peer item event (`rowsStore.peer` -> `changes.events`) on an older linked owner
    // whose `resolved_decisions` returns `[]` MUST still update the open brief and be retained!
    postedToFrame.length = 0;
    vi.mocked(workflow).mockImplementation((_tid, op) => {
      if (op === 'resolved_decisions') return Promise.resolve([]);
      return new Promise(() => {});
    });
    const peerNeed = makeDecisionNeed({
      id: `decision:${owner.id}:peer-q-1`,
      questionId: 'peer-q-1',
      itemId: 'peer-q-1',
      question: {
        ...openNeed.question!,
        id: 'peer-q-1',
      },
    });
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <RichHtmlBrief
            briefId={BRIEF_UUID}
            html={decisionBriefHtml}
            title="Rollout Decision"
            pageReplies={true}
            replyTarget={{ threadId: owner.id, locked: false }}
            needsHuman={[peerNeed]}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    const peerFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const peerPosted: unknown[] = [];
    vi.spyOn(peerFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
      peerPosted.push(msg);
    });
    await act(async () => {
      rowsStore.peer({
        threadId: owner.id,
        changed: false,
        event: {
          kind: 'item',
          threadId: owner.id,
          item: {
            ...peerNeed.question!,
            state: 'resolved',
            request: {
              ...peerNeed.question!.request!,
              questions: [
                {
                  ...peerNeed.question!.request!.questions![0],
                  answer: { selected: ['B: Full cutover now'], text: 'Answered on peer' },
                },
              ],
            },
          },
        },
      });
    });
    const peerSync = peerPosted.find(
      (
        m,
      ): m is {
        type: string;
        decisions: Array<{ needId: string; state: string; answer?: { selected: string[]; text: string } }>;
      } =>
        typeof m === 'object' &&
        m !== null &&
        (m as { type?: string }).type === 'river-pilot.decisions.sync' &&
        (m as { decisions?: Array<{ state: string }> }).decisions?.some(
          (d) => d.state === 'answered',
        ) === true,
    );
    expect(peerSync?.decisions[0]).toMatchObject({
      needId: peerNeed.id,
      state: 'answered',
      answer: { selected: ['B: Full cutover now'], text: 'Answered on peer' },
    });

    // Snapshot recovery without item events (`rowsStore.invalidate()` / `rowsStore.peersLoaded`):
    // if initial `resolved_decisions` returned empty while offline, reconnecting triggers a
    // refresh and syncs the resolved decision into the already-open brief!
    const snapshotResolvedNeed = makeDecisionNeed({
      id: `decision:${owner.id}:snap-q-1`,
      questionId: 'snap-q-1',
      resolved: true,
      resolution: 'answered',
      question: undefined,
      answer: { selected: ['B: Full cutover now'], text: 'Resolved while offline' },
    });
    vi.mocked(workflow).mockImplementation((_tid, op) => {
      if (op === 'resolved_decisions') return Promise.resolve([snapshotResolvedNeed]);
      return new Promise(() => {});
    });
    peerPosted.length = 0;
    await act(async () => {
      rowsStore.peersLoaded([owner.id]);
    });
    expect(
      peerPosted.some(
        (m) =>
          typeof m === 'object' &&
          m !== null &&
          (m as { type?: string }).type === 'river-pilot.decisions.sync' &&
          (m as { decisions?: Array<{ needId: string; state: string }> }).decisions?.some(
            (d) => d.needId === snapshotResolvedNeed.id && d.state === 'answered',
          ) === true,
      ),
    ).toBe(true);

    // Programmatic `RiverPilotBrief.mountQuestions` binding (decision has NO `brief:` reference):
    // sending `bindings` in `river-pilot.ack.sync.request` registers the explicit ID so
    // `HtmlPreview` includes that decision in `river-pilot.decisions.sync` immediately!
    const progNeed = makeDecisionNeed({
      id: `decision:${owner.id}:prog-q-1`,
      questionId: 'prog-q-1',
      context: 'No brief reference — linked only via programmatic mountQuestions',
      resolved: true,
      resolution: 'answered',
      question: undefined,
      answer: { selected: ['B: Full cutover now'], text: 'Programmatic answer' },
    });
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
          <RichHtmlBrief
            briefId={BRIEF_UUID}
            html={`<!DOCTYPE html><html><body><div id="mount"></div><script>window.RiverPilotBrief.mountQuestions(document.getElementById('mount'), {questions:[{id:'p1',question:'Pick',options:['Option A: Canary rollout','Option B: Full cutover now'],needId:'${progNeed.id}'}]});</script></body></html>`}
            title="Programmatic Brief"
            pageReplies={true}
            replyTarget={{ threadId: owner.id, locked: false }}
            needsHuman={[progNeed]}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    const progFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const progPosted: unknown[] = [];
    vi.spyOn(progFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
      progPosted.push(msg);
    });
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: progFrame.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.decisions.register', bindings: [progNeed.id] },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: progFrame.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.ack.sync.request' },
        }),
      );
    });
    const progSync = progPosted.find(
      (m): m is { type: string; decisions: Array<{ needId: string; state: string }> } =>
        typeof m === 'object' &&
        m !== null &&
        (m as { type?: string }).type === 'river-pilot.decisions.sync',
    );
    expect(progSync?.decisions).toContainEqual(
      expect.objectContaining({ needId: progNeed.id, state: 'answered' }),
    );

    // 1b. Brief runtime (`BRIEF_QUESTIONS_RUNTIME`): receiving `river-pilot.decisions.sync`
    // updates the DOM + `localStorage` (`rp-questions`) to Answered (with mapped option + note)
    // both live AND when an unopened brief boots after the decision was already answered/ignored.
    const prepared = prepareBriefHtml(decisionBriefHtml, 'light', { replies: true });
    const parsedDoc = new DOMParser().parseFromString(prepared, 'text/html');
    const runtimeCode = parsedDoc.head.querySelector('script[data-river-pilot-brief-ui="true"]')?.textContent;
    expect(runtimeCode).toBeTruthy();

    const mountRoot = document.createElement('div');
    mountRoot.append(parsedDoc.querySelector('[data-rp-questions]')!.cloneNode(true));
    document.body.append(mountRoot);
    const fakeParent = { postMessage: vi.fn() };
    const origParent = Object.getOwnPropertyDescriptor(window, 'parent');
    Object.defineProperty(window, 'parent', { configurable: true, value: fakeParent });
    localStorage.removeItem('rp-questions');
    delete (window as unknown as Record<string, unknown>).RiverPilotBrief;

    try {
      new Function(runtimeCode!)();
      expect(mountRoot.querySelector('.rp-question-card')).not.toBeNull();

      // Deliver live answered sync from host (with normalized option label + note).
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: liveAnsweredSync,
        }),
      );
      const answeredBox = mountRoot.querySelector('.rp-question-answered');
      expect(answeredBox).not.toBeNull();
      expect(answeredBox!.textContent).toContain('Answered');
      expect(answeredBox!.textContent).toContain('Option A: Canary rollout');
      expect(answeredBox!.textContent).toContain('Monitor p99 for 30m first');
      const persisted = JSON.parse(localStorage.getItem('rp-questions') ?? '{}') as {
        _rpQuestions?: Record<
          string,
          { status?: string; note?: string; answers?: Record<string, { selected: string[] }> }
        >;
      };
      expect(persisted._rpQuestions?.['rollout-decision']?.status).toBe('answered');
      expect(persisted._rpQuestions?.['rollout-decision']?.answers?.mode?.selected).toEqual([
        'Option A: Canary rollout',
      ]);
      expect(persisted._rpQuestions?.['rollout-decision']?.note).toBe('Monitor p99 for 30m first');

      // Clicking Edit and receiving a re-sync with the SAME answer but a newer `resolvedAt`
      // must keep the reopened editor intact instead of clobbering it.
      mountRoot.querySelector<HTMLButtonElement>('.rp-question-edit')!.click();
      expect(mountRoot.querySelector('.rp-question-card')).not.toBeNull();
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                ...liveAnsweredSync!.decisions[0],
                resolvedAt: '2026-12-08T22:11:30Z',
              },
            ],
          },
        }),
      );
      expect(mountRoot.querySelector('.rp-question-card')).not.toBeNull();
      expect(mountRoot.querySelector('.rp-question-answered')).toBeNull();

      // Optimistic answer withdrawn (e.g. save failed or refused -> sync reverts to `open`)
      // must restore the card to open AND recover the user's pre-sync draft!
      const rp = (
        window as unknown as {
          RiverPilotBrief: {
            mountQuestions: (
              el: Element,
              spec: unknown,
            ) => {
              setSelected: (qId: string, values: string[]) => void;
              setNote: (text: string) => void;
              getValues: () => {
                status: string;
                note: string;
                answers: Record<string, { selected: string[] }>;
              };
            };
          };
        }
      ).RiverPilotBrief;
      const optimisticEl = document.createElement('div');
      mountRoot.append(optimisticEl);
      const optimisticHandle = rp.mountQuestions(optimisticEl, {
        id: 'optimistic-rollback-card',
        questions: [
          {
            id: 'q1',
            question: 'Keep cache warm?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-opt`,
          },
        ],
      });
      optimisticHandle.setSelected('q1', ['No']);
      optimisticHandle.setNote('My unsent draft');
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-opt`,
                title: 'Keep cache warm?',
                question: 'Keep cache warm?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Yes'], text: 'Optimistic' },
              },
            ],
          },
        }),
      );
      expect(optimisticHandle.getValues().status).toBe('answered');
      // Now the optimistic answer fails/is refused and sync reports `open` again:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-opt`,
                title: 'Keep cache warm?',
                question: 'Keep cache warm?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      expect(optimisticHandle.getValues().status).toBe('open');
      expect(optimisticHandle.getValues().answers.q1.selected).toEqual(['No']);
      expect(optimisticHandle.getValues().note).toBe('My unsent draft');

      // Sequence: brief Send -> optimistic sync -> local-outbox `sent` ack -> owning-host refusal (`open` sync).
      // The `sent` ack must preserve rollback state so refusal still reopens the card with the user's draft!
      const refusedEl = document.createElement('div');
      mountRoot.append(refusedEl);
      const refusedHandle = rp.mountQuestions(refusedEl, {
        id: 'refused-after-ack-card',
        questions: [
          {
            id: 'q1',
            question: 'Apply hotfix?',
            options: ['Apply', 'Defer'],
            needId: `decision:${owner.id}:q-refused`,
          },
        ],
      });
      refusedHandle.setSelected('q1', ['Apply']);
      refusedHandle.setNote('Wait for canary green');
      fakeParent.postMessage.mockClear();
      refusedEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const refusedReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      expect(refusedReply?.nonce).toBeTruthy();
      // 1. Optimistic sync arrives while `pendingAction === 'send'`: stays pending until host ack.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-refused`,
                title: 'Apply hotfix?',
                question: 'Apply hotfix?',
                options: ['Apply', 'Defer'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Apply'], text: 'Wait for canary green' },
              },
            ],
          },
        }),
      );
      expect(refusedHandle.getValues().status).toBe('open');
      // 2. Local-outbox `sent` ack arrives.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: refusedReply!.nonce },
        }),
      );
      expect(refusedHandle.getValues().status).toBe('answered');
      // 3. Owning host refuses delivery -> sync reports decision `open` again -> card reopens with draft!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-refused`,
                title: 'Apply hotfix?',
                question: 'Apply hotfix?',
                options: ['Apply', 'Defer'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      expect(refusedHandle.getValues().status).toBe('open');
      expect(refusedHandle.getValues().answers.q1.selected).toEqual(['Apply']);
      expect(refusedHandle.getValues().note).toBe('Wait for canary green');

      // Mixed card sequence: mixed submission (1 linked decision + 1 brief-only question)
      // -> optimistic sync for the linked question -> local-outbox `sent` ack -> owning-host
      // refusal (`open` sync). Card must reopen with drafts preserved AND mark the already-sent
      // brief-only question in `completedQuestionIds` so retry does NOT re-send it to chat!
      const mixedRefusedEl = document.createElement('div');
      mountRoot.append(mixedRefusedEl);
      const mixedRefusedHandle = rp.mountQuestions(mixedRefusedEl, {
        id: 'mixed-refused-card',
        questions: [
          {
            id: 'linked',
            question: 'Scale cluster?',
            options: ['Scale up', 'Keep current'],
            needId: `decision:${owner.id}:q-mixed-refused`,
          },
          {
            id: 'briefOnly',
            question: 'Brief-only note?',
            options: ['Add chart', 'Skip chart'],
          },
        ],
      });
      mixedRefusedHandle.setSelected('linked', ['Scale up']);
      mixedRefusedHandle.setSelected('briefOnly', ['Add chart']);
      fakeParent.postMessage.mockClear();
      mixedRefusedEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const mixedInitReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      expect(mixedInitReply?.nonce).toBeTruthy();
      // 1. Optimistic sync resolves ONLY `linked` (1 of 2 questions).
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-mixed-refused`,
                title: 'Scale cluster?',
                question: 'Scale cluster?',
                options: ['Scale up', 'Keep current'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Scale up'], text: '' },
              },
            ],
          },
        }),
      );
      // 2. Local-outbox `sent` ack marks the mixed card Answered.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: mixedInitReply!.nonce },
        }),
      );
      expect(mixedRefusedHandle.getValues().status).toBe('answered');
      // 3. Owning host refuses `linked` -> sync reports `open` -> card reopens with drafts
      // intact and tags `briefOnly` in `completedQuestionIds` on resend!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-mixed-refused`,
                title: 'Scale cluster?',
                question: 'Scale cluster?',
                options: ['Scale up', 'Keep current'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      expect(mixedRefusedHandle.getValues().status).toBe('open');
      expect(mixedRefusedHandle.getValues().answers.linked.selected).toEqual(['Scale up']);
      expect(mixedRefusedHandle.getValues().answers.briefOnly.selected).toEqual(['Add chart']);
      fakeParent.postMessage.mockClear();
      mixedRefusedEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const mixedRetryReply = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as { type?: string; data?: { completedQuestionIds?: string[] } },
        )
        .find((m) => m?.type === 'river-pilot.reply');
      expect(mixedRetryReply?.data?.completedQuestionIds).toEqual(['briefOnly']);
      // If the user edits `briefOnly` after refusal, its completion snapshot invalidates
      // so the edited answer IS delivered instead of being silently dropped!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'failed', nonce: (mixedRetryReply as { nonce?: string })?.nonce },
        }),
      );
      mixedRefusedHandle.setSelected('briefOnly', ['Skip chart']);
      fakeParent.postMessage.mockClear();
      mixedRefusedEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const mixedEditedReply = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as { type?: string; data?: { completedQuestionIds?: string[] } },
        )
        .find((m) => m?.type === 'river-pilot.reply');
      expect(mixedEditedReply?.data?.completedQuestionIds).toBeUndefined();

      // Pre-ack refusal order: optimistic sync -> refusal/open sync -> local-outbox `sent` ack.
      // Card must stay `open` with draft intact and mark `briefOnly` completed so retry only
      // retries the refused linked decision.
      const preAckEl = document.createElement('div');
      mountRoot.append(preAckEl);
      const preAckHandle = rp.mountQuestions(preAckEl, {
        id: 'pre-ack-refusal-card',
        questions: [
          {
            id: 'linked',
            question: 'Flip feature flag?',
            options: ['On', 'Off'],
            needId: `decision:${owner.id}:q-pre-ack`,
          },
          {
            id: 'briefOnly',
            question: 'Include appendix?',
            options: ['Yes', 'No'],
          },
        ],
      });
      preAckHandle.setSelected('linked', ['On']);
      preAckHandle.setSelected('briefOnly', ['Yes']);
      fakeParent.postMessage.mockClear();
      preAckEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const preAckReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      // 1. Optimistic sync arrives while `pendingAction === 'send'`.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-pre-ack`,
                title: 'Flip feature flag?',
                question: 'Flip feature flag?',
                options: ['On', 'Off'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['On'], text: '' },
              },
            ],
          },
        }),
      );
      // 2. Refusal/open sync arrives BEFORE the final `sent` ack.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-pre-ack`,
                title: 'Flip feature flag?',
                question: 'Flip feature flag?',
                options: ['On', 'Off'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      // 3. Final `sent` ack arrives: card stays open (NOT Answered) and records `briefOnly` completed.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: preAckReply!.nonce },
        }),
      );
      expect(preAckHandle.getValues().status).toBe('open');
      expect(preAckHandle.getValues().answers.linked.selected).toEqual(['On']);
      fakeParent.postMessage.mockClear();
      preAckEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const preAckResend = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; data?: { completedQuestionIds?: string[] } })
        .find((m) => m?.type === 'river-pilot.reply');
      expect(preAckResend?.data?.completedQuestionIds).toEqual(['briefOnly']);

      // Failure -> host Retry -> success: refusal during pending followed by `failed` ack
      // MUST clear `refusedDuringPending` so a subsequent host Retry `sent` ack (without
      // calling `startPending()` in the iframe) cleanly marks the card Answered!
      const hostRetryClearEl = document.createElement('div');
      mountRoot.append(hostRetryClearEl);
      const hostRetryClearHandle = rp.mountQuestions(hostRetryClearEl, {
        id: 'host-retry-clear-card',
        questions: [
          {
            id: 'linked',
            question: 'Retry flag?',
            options: ['On', 'Off'],
            needId: `decision:${owner.id}:q-hr-clear`,
          },
          {
            id: 'briefOnly',
            question: 'Include summary?',
            options: ['Yes', 'No'],
          },
        ],
      });
      hostRetryClearHandle.setSelected('linked', ['On']);
      hostRetryClearHandle.setSelected('briefOnly', ['Yes']);
      fakeParent.postMessage.mockClear();
      hostRetryClearEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const hrReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-hr-clear`,
                title: 'Retry flag?',
                question: 'Retry flag?',
                options: ['On', 'Off'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['On'], text: '' },
              },
            ],
          },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-hr-clear`,
                title: 'Retry flag?',
                question: 'Retry flag?',
                options: ['On', 'Off'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      // Host emits `failed` ack (clearing `refusedDuringPending`):
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'failed', nonce: hrReply!.nonce },
        }),
      );
      // Host Retry button succeeds directly and emits `sent` ack for the same nonce:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: hrReply!.nonce },
        }),
      );
      expect(hostRetryClearHandle.getValues().status).toBe('answered');

      // Sibling linked preservation: 2 linked decisions + 1 brief-only question where D1 succeeds
      // and D2 is refused after ack. Recovery preserves BOTH D1 and briefOnly in `completedQuestionIds`
      // so resend only retries D2 and never re-sends D1 to chat!
      const siblingEl = document.createElement('div');
      mountRoot.append(siblingEl);
      const siblingHandle = rp.mountQuestions(siblingEl, {
        id: 'sibling-mixed-card',
        questions: [
          {
            id: 'd1',
            question: 'Keep backups?',
            options: ['Keep', 'Drop'],
            needId: `decision:${owner.id}:q-sib-1`,
          },
          {
            id: 'd2',
            question: 'Rotate keys?',
            options: ['Rotate', 'Skip'],
            needId: `decision:${owner.id}:q-sib-2`,
          },
          {
            id: 'noteQ',
            question: 'Brief-only preference?',
            options: ['Short', 'Detailed'],
          },
        ],
      });
      siblingHandle.setSelected('d1', ['Keep']);
      siblingHandle.setSelected('d2', ['Rotate']);
      siblingHandle.setSelected('noteQ', ['Short']);
      fakeParent.postMessage.mockClear();
      siblingEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const siblingReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-sib-1`,
                title: 'Keep backups?',
                question: 'Keep backups?',
                options: ['Keep', 'Drop'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Keep'], text: '' },
              },
              {
                needId: `decision:${owner.id}:q-sib-2`,
                title: 'Rotate keys?',
                question: 'Rotate keys?',
                options: ['Rotate', 'Skip'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Rotate'], text: '' },
              },
            ],
          },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: siblingReply!.nonce },
        }),
      );
      expect(siblingHandle.getValues().status).toBe('answered');
      // D1 stays answered while D2 is refused (`open`).
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-sib-1`,
                title: 'Keep backups?',
                question: 'Keep backups?',
                options: ['Keep', 'Drop'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Keep'], text: '' },
              },
              {
                needId: `decision:${owner.id}:q-sib-2`,
                title: 'Rotate keys?',
                question: 'Rotate keys?',
                options: ['Rotate', 'Skip'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      expect(siblingHandle.getValues().status).toBe('open');
      fakeParent.postMessage.mockClear();
      siblingEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const siblingResend = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; data?: { completedQuestionIds?: string[] } })
        .find((m) => m?.type === 'river-pilot.reply');
      expect(siblingResend?.data?.completedQuestionIds?.sort()).toEqual(['d1', 'noteQ']);

      // Explicit IDs are binding in the brief runtime too: a card explicitly targeting
      // `decision:...:stale` must NOT heuristically hydrate from a different brief-referencing decision.
      const bindingEl = document.createElement('div');
      mountRoot.append(bindingEl);
      const bindingHandle = rp.mountQuestions(bindingEl, {
        id: 'binding-explicit-card',
        questions: [
          {
            id: 'q1',
            question: 'Which rollout mode should we use?',
            options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
            needId: `decision:${owner.id}:already-gone`,
          },
        ],
      });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:other-brief-card`,
                title: 'Which rollout mode should we use?',
                question: 'Which rollout mode should we use?',
                options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Option A: Canary rollout'], text: 'Wrong card' },
              },
            ],
          },
        }),
      );
      expect(bindingHandle.getValues().status).toBe('open');

      // Partially completed open mixed card:
      // 1. Optimistic sync overwrites `linked` while card stays `open`, user edits sibling
      //    `briefOnly`, then refusal (`open` sync) restores `linked`'s pre-sync draft while
      //    preserving the user's edits to `briefOnly`.
      // 2. When `linked` IS answered on Needs you (stays answered while card stays `open`),
      //    submitting the card excludes the unchanged synced `linked` answer via
      //    `completedQuestionIds` (unless the user deliberately edits `linked`!).
      const partialEl = document.createElement('div');
      mountRoot.append(partialEl);
      const partialHandle = rp.mountQuestions(partialEl, {
        id: 'partial-sync-card',
        questions: [
          {
            id: 'linked',
            question: 'Enable alerts?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-partial`,
          },
          {
            id: 'briefOnly',
            question: 'Chart style?',
            options: ['Chart A', 'Chart B'],
          },
        ],
      });
      partialHandle.setSelected('linked', ['No']);
      partialHandle.setSelected('briefOnly', ['Chart A']);
      // Optimistic sync overwrites `linked` while card stays open:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-partial`,
                title: 'Enable alerts?',
                question: 'Enable alerts?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Yes'], text: '' },
              },
            ],
          },
        }),
      );
      expect(partialHandle.getValues().status).toBe('open');
      expect(partialHandle.getValues().answers.linked.selected).toEqual(['Yes']);
      // User edits sibling while card is open:
      partialHandle.setSelected('briefOnly', ['Chart B']);
      // Refusal arrives (`open` sync) -> restores `linked` to 'No', keeps sibling 'Chart B'!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-partial`,
                title: 'Enable alerts?',
                question: 'Enable alerts?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      expect(partialHandle.getValues().status).toBe('open');
      expect(partialHandle.getValues().answers.linked.selected).toEqual(['No']);
      expect(partialHandle.getValues().answers.briefOnly.selected).toEqual(['Chart B']);

      // Now Needs you really answers `linked` -> card stays open -> user clicks Send ->
      // unchanged synchronized `linked` is marked in `completedQuestionIds` so host sends ONLY `briefOnly`!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-partial`,
                title: 'Enable alerts?',
                question: 'Enable alerts?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Yes'], text: '' },
              },
            ],
          },
        }),
      );
      fakeParent.postMessage.mockClear();
      partialEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const partialReply = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as {
              type?: string;
              text?: string;
              data?: { completedQuestionIds?: string[] };
            },
        )
        .find((m) => m?.type === 'river-pilot.reply');
      expect(partialReply?.data?.completedQuestionIds).toEqual(['linked']);
      expect(partialReply?.text).toBe('Chart B');
      // Feed the iframe's exact emitted reply directly into `matchBriefSubmissionToOpenNeeds`
      // (after `linked` closed on Needs you): only `briefOnly` remains unmatched!
      const partialHostMatch = matchBriefSubmissionToOpenNeeds(
        BRIEF_UUID,
        owner.id,
        'send',
        partialReply!.data,
        [],
        new Map(),
        new Set(partialReply!.data?.completedQuestionIds ?? []),
      );
      expect(partialHostMatch?.unmatched.map((q) => q.id)).toEqual(['briefOnly']);

      // Changing a card's explicit `needId`/`decisionId` binding while keeping the same
      // question text and options MUST change its fingerprint and invalidate stale Answered state!
      const rebindEl1 = document.createElement('div');
      mountRoot.append(rebindEl1);
      const rebind1 = rp.mountQuestions(rebindEl1, {
        id: 'rebind-card',
        questions: [
          {
            id: 'q1',
            question: 'Approve cutover?',
            options: ['Approve', 'Hold'],
            needId: `decision:${owner.id}:old-cutover`,
          },
        ],
      });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:old-cutover`,
                title: 'Approve cutover?',
                question: 'Approve cutover?',
                options: ['Approve', 'Hold'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Approve'], text: '' },
              },
            ],
          },
        }),
      );
      expect(rebind1.getValues().status).toBe('answered');
      // Mount a revised card with the SAME cardId, question, and options, but a NEW `needId`:
      const rebindEl2 = document.createElement('div');
      mountRoot.append(rebindEl2);
      // Clear allocated card IDs by reusing the same card storage slot via fresh runtime mount
      // or direct persisted check: mount under a new element after resetting `usedCardIds`
      // is verified by checking `rp-questions` fingerprint mismatch on a fresh boot.
      const savedBeforeRebind = JSON.parse(localStorage.getItem('rp-questions') ?? '{}') as {
        _rpQuestions?: Record<string, { fingerprint?: string }>;
      };
      const oldFp = savedBeforeRebind._rpQuestions?.['rebind-card']?.fingerprint;
      expect(oldFp).toContain(`decision:${owner.id}:old-cutover`);
      rebindEl2.remove();

      // Skip-all linked card + Additional note: optimistic `skipped` sync must NOT close
      // the card while the separate note chat save is still pending, and a `failed` ack
      // must keep the card open with the note and visible error!
      const skipNoteEl = document.createElement('div');
      mountRoot.append(skipNoteEl);
      const skipNoteHandle = rp.mountQuestions(skipNoteEl, {
        id: 'skip-with-note-card',
        questions: [
          {
            id: 'q1',
            question: 'Deploy Friday?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-skip-note`,
          },
        ],
      });
      skipNoteHandle.setNote('Deferring until benchmarks finish');
      fakeParent.postMessage.mockClear();
      skipNoteEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const skipNoteReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      expect(skipNoteReply?.nonce).toBeTruthy();
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-skip-note`,
                title: 'Deploy Friday?',
                question: 'Deploy Friday?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
            ],
          },
        }),
      );
      // Card remains open/pending while waiting on the note ack!
      expect(skipNoteHandle.getValues().status).toBe('open');
      expect(skipNoteHandle.getValues().note).toBe('Deferring until benchmarks finish');
      // Note outbox save fails -> card stays open with visible error and preserved note.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'failed', nonce: skipNoteReply!.nonce },
        }),
      );
      expect(skipNoteHandle.getValues().status).toBe('open');
      expect(skipNoteHandle.getValues().note).toBe('Deferring until benchmarks finish');
      expect(skipNoteEl.textContent).toContain('Could not send');

      // Mixed card where Q1 was answered on Needs you, user skips Q2 + adds a note:
      // `allResolvedSkipped` is false, yet the card MUST stay pending until the note's
      // host ack arrives (never prematurely closing as Answered before note saves).
      const q1AnsQ2SkipNoteEl = document.createElement('div');
      mountRoot.append(q1AnsQ2SkipNoteEl);
      const q1AnsQ2SkipNoteHandle = rp.mountQuestions(q1AnsQ2SkipNoteEl, {
        id: 'q1-ans-q2-skip-note',
        questions: [
          {
            id: 'q1',
            question: 'First gate?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-mix-note-1`,
          },
          {
            id: 'q2',
            question: 'Second gate?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-mix-note-2`,
          },
        ],
      });
      // Q1 answered via Needs you:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-mix-note-1`,
                title: 'First gate?',
                question: 'First gate?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Yes'], text: '' },
              },
            ],
          },
        }),
      );
      // User skips Q2 (second per-question Skip toggle) and adds a note, then clicks Send:
      [...q1AnsQ2SkipNoteEl.querySelectorAll<HTMLButtonElement>('button')]
        .filter((b) => b.textContent?.includes('Skip'))[1]!
        .click();
      q1AnsQ2SkipNoteHandle.setNote('Explaining Q2 skip');
      fakeParent.postMessage.mockClear();
      q1AnsQ2SkipNoteEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      expect(
        fakeParent.postMessage.mock.calls.some(
          (call) => (call[0] as { type?: string })?.type === 'river-pilot.reply',
        ),
      ).toBe(true);
      // Optimistic sync resolves Q2 as skipped while note chat save is still in flight:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-mix-note-1`,
                title: 'First gate?',
                question: 'First gate?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Yes'], text: '' },
              },
              {
                needId: `decision:${owner.id}:q-mix-note-2`,
                title: 'Second gate?',
                question: 'Second gate?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
            ],
          },
        }),
      );
      expect(q1AnsQ2SkipNoteHandle.getValues().status).toBe('open');
      expect(q1AnsQ2SkipNoteHandle.getValues().note).toBe('Explaining Q2 skip');

      // Failed-before-sync ordering + late refusal after note delivery on a 2-question
      // skipped-with-note card:
      const twoSkipNoteEl = document.createElement('div');
      mountRoot.append(twoSkipNoteEl);
      const twoSkipNoteHandle = rp.mountQuestions(twoSkipNoteEl, {
        id: 'two-skip-note-card',
        questions: [
          {
            id: 's1',
            question: 'Skip gate 1?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-skip-1`,
          },
          {
            id: 's2',
            question: 'Skip gate 2?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-skip-2`,
          },
        ],
      });
      for (const skipBtn of [...twoSkipNoteEl.querySelectorAll<HTMLButtonElement>('button')].filter(
        (b) => b.textContent?.includes('Skip'),
      )) {
        skipBtn.click();
      }
      twoSkipNoteHandle.setNote('Holding both gates pending soak');
      fakeParent.postMessage.mockClear();
      twoSkipNoteEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const twoSkipReply1 = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      // Case A: `failed` ack arrives BEFORE the first `decisions.sync`!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'failed', nonce: twoSkipReply1!.nonce },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-skip-1`,
                title: 'Skip gate 1?',
                question: 'Skip gate 1?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
              {
                needId: `decision:${owner.id}:q-skip-2`,
                title: 'Skip gate 2?',
                question: 'Skip gate 2?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
            ],
          },
        }),
      );
      expect(twoSkipNoteHandle.getValues().status).toBe('open');
      expect(twoSkipNoteEl.textContent).toContain('Could not send');

      // Case B: Retry succeeds (`sent` ack delivers the note), then `s2` is later refused (`open` sync).
      // Card reopens preserving BOTH `s1` completion AND `noteDelivered: true` so retry does NOT resend the note!
      fakeParent.postMessage.mockClear();
      twoSkipNoteEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const twoSkipReply2 = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: twoSkipReply2!.nonce },
        }),
      );
      expect(twoSkipNoteHandle.getValues().status).toBe('answered');
      // `s2` is later refused (`open`):
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-skip-1`,
                title: 'Skip gate 1?',
                question: 'Skip gate 1?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
              {
                needId: `decision:${owner.id}:q-skip-2`,
                title: 'Skip gate 2?',
                question: 'Skip gate 2?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      expect(twoSkipNoteHandle.getValues().status).toBe('open');
      fakeParent.postMessage.mockClear();
      twoSkipNoteEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const twoSkipResend = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as {
              type?: string;
              data?: { completedQuestionIds?: string[]; noteDelivered?: boolean };
            },
        )
        .find((m) => m?.type === 'river-pilot.reply');
      expect(twoSkipResend?.data?.completedQuestionIds).toEqual(['s1']);
      expect(twoSkipResend?.data?.noteDelivered).toBe(true);
      // Feeding the exact emitted retry into `matchBriefSubmissionToOpenNeeds` only resolves `s2`
      // with `unattachedNote === ''` (no duplicate note chat!).
      const s2OpenNeed = makeDecisionNeed({
        id: `decision:${owner.id}:q-skip-2`,
        questionId: 'q-skip-2',
        title: 'Skip gate 2?',
        context: `See brief:${BRIEF_UUID}`,
        question: {
          ...openNeed.question!,
          id: 'q-skip-2',
          request: {
            id: 'q-skip-2',
            question: true,
            blocking: false,
            questions: [{ id: 'sq-2', question: 'Skip gate 2?', options: ['Yes', 'No'] }],
          },
        },
      });
      const twoSkipHostMatch = matchBriefSubmissionToOpenNeeds(
        BRIEF_UUID,
        owner.id,
        'send',
        twoSkipResend!.data,
        [s2OpenNeed],
        new Map(),
        new Set(twoSkipResend!.data?.completedQuestionIds ?? []),
      );
      expect(twoSkipHostMatch?.matchedCount).toBe(1);
      expect(twoSkipHostMatch?.unmatched).toHaveLength(0);
      expect(twoSkipHostMatch?.unattachedNote).toBe('');

      // Large Ignore payload (25 questions >24 and >8 KiB combined) includes EVERY question's
      // ID and explicit `needId` binding in `items` rather than truncating at 24!
      const largeIgnoreEl = document.createElement('div');
      mountRoot.append(largeIgnoreEl);
      rp.mountQuestions(largeIgnoreEl, {
        id: 'large-ignore-card',
        questions: Array.from({ length: 25 }, (_, idx) => ({
          id: `custom-id-${idx + 1}`,
          question: `Long decision question #${idx + 1}: ${'detail '.repeat(55)}`,
          options: ['Yes', 'No'],
          needId: `decision:${owner.id}:large-ign-${idx + 1}`,
        })),
      });
      fakeParent.postMessage.mockClear();
      [...largeIgnoreEl.querySelectorAll<HTMLButtonElement>('button')]
        .find((b) => b.textContent === 'Ignore')!
        .click();
      const largeIgnoreMsg = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as {
              type?: string;
              action?: string;
              data?: { items?: Array<{ id?: string; needId?: string }> };
            },
        )
        .find((m) => m?.type === 'river-pilot.reply' && m.action === 'ignore');
      expect(largeIgnoreMsg?.data?.items).toHaveLength(25);
      expect(largeIgnoreMsg?.data?.items?.[24]).toMatchObject({
        id: 'custom-id-25',
        needId: `decision:${owner.id}:large-ign-25`,
      });

      // Single-question card: `failed` ack BEFORE `skipped` sync must preserve BOTH open status AND note!
      const singleFailedNoteEl = document.createElement('div');
      mountRoot.append(singleFailedNoteEl);
      const singleFailedNoteHandle = rp.mountQuestions(singleFailedNoteEl, {
        id: 'single-failed-note-card',
        questions: [
          {
            id: 'q1',
            question: 'Ship today?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-single-fail-note`,
          },
        ],
      });
      singleFailedNoteHandle.setNote('Keep note intact after failed ack');
      fakeParent.postMessage.mockClear();
      singleFailedNoteEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const singleFailedReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'failed', nonce: singleFailedReply!.nonce },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-single-fail-note`,
                title: 'Ship today?',
                question: 'Ship today?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
            ],
          },
        }),
      );
      expect(singleFailedNoteHandle.getValues().status).toBe('open');
      expect(singleFailedNoteHandle.getValues().note).toBe('Keep note intact after failed ack');

      // Completed submission (`sent` ack already applied, nonce removed from `trackedNonces`,
      // NO `appliedDecisionTokens` as after a crash before sync flush) MUST reopen cleanly
      // when the host replays a correlated `failed` downgrade ack!
      const downgradeEl = document.createElement('div');
      mountRoot.append(downgradeEl);
      const downgradeHandle = rp.mountQuestions(downgradeEl, {
        id: 'downgrade-after-sent-card',
        questions: [
          {
            id: 'q1',
            question: 'Deploy v3?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-downgrade`,
          },
        ],
      });
      downgradeHandle.setSelected('q1', ['Yes']);
      fakeParent.postMessage.mockClear();
      downgradeEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const downgradeReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      // 1. Host acknowledges `sent` (removes nonce from `trackedNonces`, adds to `appliedNonces`).
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: downgradeReply!.nonce },
        }),
      );
      expect(downgradeHandle.getValues().status).toBe('answered');
      // 2. Host later downgrades that exact nonce to `failed` (without any prior `appliedDecisionTokens`):
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.ack',
            status: 'failed',
            nonce: downgradeReply!.nonce,
            cardId: 'downgrade-after-sent-card',
            cardAction: 'send',
          },
        }),
      );
      expect(downgradeHandle.getValues().status).toBe('open');
      expect(downgradeHandle.getValues().answers.q1.selected).toEqual(['Yes']);
      expect(downgradeEl.textContent).toContain('Could not send');

      // Historical failure replay: submission A fails, user edits to B and B succeeds;
      // replaying A's failure later MUST NOT reopen the card or overwrite B!
      const histEl = document.createElement('div');
      mountRoot.append(histEl);
      const histHandle = rp.mountQuestions(histEl, {
        id: 'historical-fail-card',
        questions: [{ id: 'q1', question: 'Pick env?', options: ['Staging', 'Prod'] }],
      });
      histHandle.setSelected('q1', ['Staging']);
      fakeParent.postMessage.mockClear();
      histEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const histReplyA = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'failed', nonce: histReplyA!.nonce },
        }),
      );
      histHandle.setSelected('q1', ['Prod']);
      fakeParent.postMessage.mockClear();
      histEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const histReplyB = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: histReplyB!.nonce },
        }),
      );
      expect(histHandle.getValues().status).toBe('answered');
      // Replay stale failure from A -> must NOT reopen or revert B!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'failed', nonce: histReplyA!.nonce },
        }),
      );
      expect(histHandle.getValues().status).toBe('answered');
      expect(histHandle.getValues().answers.q1.selected).toEqual(['Prod']);

      // Historical resolved decision -> answered brief -> newer active decision with different
      // `needId` opens -> card MUST reopen cleanly with cleared selection, and once the newer
      // decision resolves, the newest resolution updates the brief cleanly!
      const supersededEl = document.createElement('div');
      mountRoot.append(supersededEl);
      const supersededHandle = rp.mountQuestions(supersededEl, {
        id: 'superseded-brief-card',
        questions: [{ id: 'q1', question: 'Deploy?', options: ['Yes', 'No'] }],
      });
      // 1. First, the brief displays the answered old v1 decision.
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:deploy-v1`,
                title: 'Deploy?',
                question: 'Deploy?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                resolvedAt: '2026-12-08T20:00:00Z',
                answer: { selected: ['No'], text: 'Old v1 answer' },
              },
            ],
          },
        }),
      );
      expect(supersededHandle.getValues().status).toBe('answered');
      expect(supersededHandle.getValues().answers.q1.selected).toEqual(['No']);
      // 2. Now a newer active "[P1] Deploy?" (different needId) opens referencing the same brief:
      // card MUST reopen cleanly without keeping the obsolete v1 answer!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:deploy-v2`,
                title: '[P1] Deploy?',
                question: '[P1] Deploy?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'open',
              },
              {
                needId: `decision:${owner.id}:deploy-v1`,
                title: 'Deploy?',
                question: 'Deploy?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                resolvedAt: '2026-12-08T20:00:00Z',
                answer: { selected: ['No'], text: 'Old v1 answer' },
              },
            ],
          },
        }),
      );
      expect(supersededHandle.getValues().status).toBe('open');
      expect(supersededHandle.getValues().answers.q1.selected).toEqual([]);
      expect(supersededHandle.getValues().note).toBe('');
      // Now the newer v2 decision is answered with 'Yes' (sorted newest first):
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:deploy-v2`,
                title: '[P1] Deploy?',
                question: '[P1] Deploy?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                resolvedAt: '2026-12-08T22:30:00Z',
                answer: { selected: ['Yes'], text: 'New v2 answer' },
              },
              {
                needId: `decision:${owner.id}:deploy-v1`,
                title: 'Deploy?',
                question: 'Deploy?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                resolvedAt: '2026-12-08T20:00:00Z',
                answer: { selected: ['No'], text: 'Old v1 answer' },
              },
            ],
          },
        }),
      );
      expect(supersededHandle.getValues().status).toBe('answered');
      expect(supersededHandle.getValues().answers.q1.selected).toEqual(['Yes']);
      expect(supersededHandle.getValues().note).toBe('New v2 answer');

      // Mixed-card Ignore succeeded in chat, then linked skip was refused (`open` sync):
      // clicking Send on the reopened card with preserved selections MUST NOT suppress
      // the brief-only question's selections as already delivered!
      const ignoreThenSendEl = document.createElement('div');
      mountRoot.append(ignoreThenSendEl);
      const ignoreThenSendHandle = rp.mountQuestions(ignoreThenSendEl, {
        id: 'ignore-then-send-card',
        questions: [
          {
            id: 'linked',
            question: 'Enable alerts?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-ign-send`,
          },
          {
            id: 'briefOnly',
            question: 'Chart style?',
            options: ['Chart A', 'Chart B'],
          },
        ],
      });
      ignoreThenSendHandle.setSelected('linked', ['Yes']);
      ignoreThenSendHandle.setSelected('briefOnly', ['Chart A']);
      fakeParent.postMessage.mockClear();
      [...ignoreThenSendEl.querySelectorAll<HTMLButtonElement>('button')]
        .find((b) => b.textContent === 'Ignore')!
        .click();
      const ignReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      // Optimistic skipped sync + sent ack closes card as Skipped:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-ign-send`,
                title: 'Enable alerts?',
                question: 'Enable alerts?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
            ],
          },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: ignReply!.nonce },
        }),
      );
      expect(ignoreThenSendHandle.getValues().status).toBe('skipped');
      // Now linked skip is refused (`open` sync) -> card reopens with preserved selections!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-ign-send`,
                title: 'Enable alerts?',
                question: 'Enable alerts?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      expect(ignoreThenSendHandle.getValues().status).toBe('open');
      // User now clicks Send (delivering preserved `Chart A` selection) -> `briefOnly` MUST NOT be in completedQuestionIds!
      fakeParent.postMessage.mockClear();
      ignoreThenSendEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const sendAfterIgnore = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as { type?: string; data?: { completedQuestionIds?: string[] } },
        )
        .find((m) => m?.type === 'river-pilot.reply');
      expect(sendAfterIgnore?.data?.completedQuestionIds).toBeUndefined();

      // Failed mixed ack with `chatDelivered: true`: even if the user edits the refused
      // linked answer (creating a NEW nonce!), the iframe persists `completedOutboxSnapshots`
      // for the already-delivered brief-only question and note so retry does NOT resend them!
      const failedChatDeliveredEl = document.createElement('div');
      mountRoot.append(failedChatDeliveredEl);
      const failedChatDeliveredHandle = rp.mountQuestions(failedChatDeliveredEl, {
        id: 'failed-chat-delivered-card',
        questions: [
          {
            id: 'linked',
            question: 'Deploy target?',
            options: ['Canary', 'Full'],
            needId: `decision:${owner.id}:q-fcd`,
          },
          {
            id: 'briefOnly',
            question: 'Extra note choice?',
            options: ['Brief A', 'Brief B'],
          },
        ],
      });
      // Establish `latestMatchedState` via initial open sync:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-fcd`,
                title: 'Deploy target?',
                question: 'Deploy target?',
                options: ['Canary', 'Full'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      failedChatDeliveredHandle.setSelected('linked', ['Canary']);
      failedChatDeliveredHandle.setSelected('briefOnly', ['Brief A']);
      failedChatDeliveredHandle.setNote('Keep metrics dashboard open');
      fakeParent.postMessage.mockClear();
      failedChatDeliveredEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const fcdReply1 = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      // Host reports `failed` with `chatDelivered: true` (linked answer refused while chat succeeded):
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.ack',
            status: 'failed',
            nonce: fcdReply1!.nonce,
            chatDelivered: true,
          },
        }),
      );
      // User edits the refused linked answer (new nonce!), leaving `briefOnly` and `note` unchanged:
      failedChatDeliveredHandle.setSelected('linked', ['Full']);
      fakeParent.postMessage.mockClear();
      failedChatDeliveredEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const fcdReply2 = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as {
              type?: string;
              nonce?: string;
              data?: { completedQuestionIds?: string[]; noteDelivered?: boolean };
            },
        )
        .find((m) => m?.type === 'river-pilot.reply');
      expect(fcdReply2?.nonce).not.toBe(fcdReply1?.nonce);
      expect(fcdReply2?.data?.completedQuestionIds).toEqual(['briefOnly']);
      expect(fcdReply2?.data?.noteDelivered).toBe(true);
      // Editing `briefOnly` to 'Brief B' and replaying the old failure ack MUST still record
      // the original snapshot 'Brief A', so the edit 'Brief B' is NOT suppressed as delivered!
      failedChatDeliveredHandle.setSelected('briefOnly', ['Brief B']);
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.ack',
            status: 'failed',
            nonce: fcdReply1!.nonce,
            chatDelivered: true,
          },
        }),
      );
      fakeParent.postMessage.mockClear();
      failedChatDeliveredEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const fcdReply3 = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as {
              type?: string;
              data?: { completedQuestionIds?: string[] };
            },
        )
        .find((m) => m?.type === 'river-pilot.reply');
      expect(fcdReply3?.data?.completedQuestionIds).toBeUndefined();

      // Withdrawn question after Send -> optimistic sync -> local `sent` ack:
      // 1. An empty `decisions: []` sync (e.g. older peer lacking `RESOLVED_DECISIONS` or
      //    100-row cap) MUST preserve persisted Answered state!
      // 2. An explicit `state: 'withdrawn'` sync (agent withdrew / server refused queued
      //    answer) MUST reopen the card and restore the user's pre-sync draft, even after
      //    local-outbox `sent` ack!
      const withdrawnOptEl = document.createElement('div');
      mountRoot.append(withdrawnOptEl);
      const withdrawnOptHandle = rp.mountQuestions(withdrawnOptEl, {
        id: 'withdrawn-optimistic-card',
        questions: [
          {
            id: 'q1',
            question: 'Run migration?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-withdrawn-opt`,
          },
        ],
      });
      withdrawnOptHandle.setSelected('q1', ['No']);
      fakeParent.postMessage.mockClear();
      withdrawnOptEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const withdrawnSendReply = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      // Optimistic sync arrives while pending, then local `sent` ack marks card Answered:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-withdrawn-opt`,
                title: 'Run migration?',
                question: 'Run migration?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['No'], text: '' },
              },
            ],
          },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: withdrawnSendReply!.nonce },
        }),
      );
      expect(withdrawnOptHandle.getValues().status).toBe('answered');
      // Empty `decisions: []` from older peer MUST preserve Answered state:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.decisions.sync', decisions: [] },
        }),
      );
      expect(withdrawnOptHandle.getValues().status).toBe('answered');
      // Explicit `state: 'withdrawn'` reopens the card cleanly and preserves the draft!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-withdrawn-opt`,
                title: 'Run migration?',
                question: 'Run migration?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'withdrawn',
              },
            ],
          },
        }),
      );
      expect(withdrawnOptHandle.getValues().status).toBe('open');
      expect(withdrawnOptHandle.getValues().answers.q1.selected).toEqual(['No']);

      // Explicit `questionId`-bound card: optimistic answer via Needs you marks card Answered,
      // then re-declaration replaces the question with a new ID and emits `withdrawn` with
      // `replacesNeedId` for the old `questionId` -> card reopens and restores pre-sync draft!
      const replacedQidEl = document.createElement('div');
      mountRoot.append(replacedQidEl);
      const replacedQidHandle = rp.mountQuestions(replacedQidEl, {
        id: 'replaced-qid-card',
        questions: [
          {
            id: 'q1',
            question: 'Confirm release?',
            options: ['Yes', 'No'],
            questionId: 'q-old-v1',
          },
        ],
      });
      replacedQidHandle.setSelected('q1', ['No']);
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:redecl-card`,
                questionId: 'q-old-v1',
                title: 'Confirm release?',
                question: 'Confirm release?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Yes'], text: 'Queued optimistic answer' },
              },
            ],
          },
        }),
      );
      expect(replacedQidHandle.getValues().status).toBe('answered');
      // Decision is re-declared with `q-new-v2` across a restart: Rust `resolved_decisions`
      // emits synthetic `decision:<thread>:replaced:q-old-v1` (with `questionId: 'q-old-v1'`,
      // NO `replacesNeedId` needed!) -> matched via persisted `appliedDecisionQids` -> card
      // reopens and restores pre-sync draft!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:redecl-card`,
                questionId: 'q-new-v2',
                title: 'Confirm release?',
                question: 'Confirm release?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'open',
              },
              {
                needId: `decision:${owner.id}:replaced:q-old-v1`,
                questionId: 'q-old-v1',
                title: 'Confirm release?',
                question: 'Confirm release?',
                options: ['Yes', 'No'],
                referencesBrief: false,
                state: 'withdrawn',
              },
            ],
          },
        }),
      );
      expect(replacedQidHandle.getValues().status).toBe('open');
      expect(replacedQidHandle.getValues().answers.q1.selected).toEqual(['No']);

      // And `buildDecisionSyncEntries` synthesizes a `withdrawn` entry for refused outbox
      // question IDs matching explicit brief bindings even on older peers returning `[]`.
      const refusedSync = buildDecisionSyncEntries(
        BRIEF_UUID,
        owner.id,
        [],
        new Map(),
        new Set(['q-old-v1']),
        new Set(['q-old-v1']),
      );
      expect(refusedSync).toContainEqual(
        expect.objectContaining({
          questionId: 'q-old-v1',
          state: 'withdrawn',
          referencesBrief: false,
        }),
      );

      // Replacement + history refresh + refusal with a held answer: even if live and fetched
      // replacement records carry distinct synthetic `needId`s for the same `questionId`,
      // `buildDecisionSyncEntries` deduplicates by `questionId` so only one withdrawal is emitted!
      const liveReplacedNeed = makeDecisionNeed({
        id: `decision:${owner.id}:orig:replaced:q-dup-1`,
        questionId: 'q-dup-1',
        resolved: true,
        resolution: 'resolved_by_thread',
        question: {
          ...openNeed.question!,
          id: 'q-dup-1',
          state: 'resolved',
          request: {
            ...openNeed.question!.request!,
            skipReason: 'Needs you: replaced',
          },
        },
      });
      const fetchedReplacedNeed = makeDecisionNeed({
        id: `decision:${owner.id}:replaced:q-dup-1`,
        questionId: 'q-dup-1',
        resolved: true,
        resolution: 'resolved_by_thread',
        question: liveReplacedNeed.question,
      });
      // First while held answer exists: single answered entry (deduped by questionId).
      const dedupedHeld = buildDecisionSyncEntries(
        BRIEF_UUID,
        owner.id,
        [liveReplacedNeed, fetchedReplacedNeed],
        new Map([['q-dup-1', { 'q-field-1': { selected: ['Option A'], text: '' } }]]),
        new Set(['q-dup-1']),
      );
      expect(dedupedHeld.filter((e) => e.questionId === 'q-dup-1')).toHaveLength(1);
      expect(dedupedHeld[0].state).toBe('answered');
      // After refusal clears held answer: single withdrawn entry (deduped by questionId)!
      const dedupedWithdrawn = buildDecisionSyncEntries(
        BRIEF_UUID,
        owner.id,
        [liveReplacedNeed, fetchedReplacedNeed],
        new Map(),
        new Set(['q-dup-1']),
      );
      expect(dedupedWithdrawn.filter((e) => e.questionId === 'q-dup-1')).toHaveLength(1);
      expect(dedupedWithdrawn[0].state).toBe('withdrawn');

      // Implicitly linked card (ordinary `q.id = 'q1'`, NO explicit `questionId` in spec)
      // on an older host: optimistic answer persists `appliedDecisionQids['q1'] = 'q-implicit-99'`,
      // and on reopen the refused `withdrawn` entry matches via Pass 4 `appliedQid` and restores draft!
      const implRefusedEl = document.createElement('div');
      mountRoot.append(implRefusedEl);
      const implRefusedHandle = rp.mountQuestions(implRefusedEl, {
        id: 'implicit-refused-card',
        questions: [{ id: 'q1', question: 'Keep replica?', options: ['Yes', 'No'] }],
      });
      implRefusedHandle.setSelected('q1', ['No']);
      fakeParent.postMessage.mockClear();
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:impl-99`,
                questionId: 'q-implicit-99',
                title: 'Keep replica?',
                question: 'Keep replica?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'answered',
                answer: { selected: ['Yes'], text: 'Offline answer' },
              },
            ],
          },
        }),
      );
      expect(implRefusedHandle.getValues().status).toBe('answered');
      // Learning `q-implicit-99` republishes `river-pilot.decisions.register` with the learned UUID!
      expect(fakeParent.postMessage).toHaveBeenCalledWith(
        expect.objectContaining({
          type: 'river-pilot.decisions.register',
          bindings: expect.arrayContaining(['q-implicit-99']),
        }),
        '*',
      );
      // Older host withdrew & refused `q-implicit-99` -> only the refused `withdrawn` entry arrives:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:replaced:q-implicit-99`,
                questionId: 'q-implicit-99',
                title: '',
                question: '',
                options: [],
                referencesBrief: false,
                state: 'withdrawn',
              },
            ],
          },
        }),
      );
      expect(implRefusedHandle.getValues().status).toBe('open');
      expect(implRefusedHandle.getValues().answers.q1.selected).toEqual(['No']);

      // Replayed `sent` ack BEFORE first skipped-decision sync on a 2-question skipped+note
      // card must preserve acknowledged provenance (`autoResolvedFromSync` stays false) so a
      // later refusal still records `noteDelivered: true` on resend!
      const sentBeforeSyncEl = document.createElement('div');
      mountRoot.append(sentBeforeSyncEl);
      const sentBeforeSyncHandle = rp.mountQuestions(sentBeforeSyncEl, {
        id: 'sent-before-sync-card',
        questions: [
          {
            id: 'a1',
            question: 'Gate A?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-sbs-1`,
          },
          {
            id: 'a2',
            question: 'Gate B?',
            options: ['Yes', 'No'],
            needId: `decision:${owner.id}:q-sbs-2`,
          },
        ],
      });
      for (const skipBtn of [...sentBeforeSyncEl.querySelectorAll<HTMLButtonElement>('button')].filter(
        (b) => b.textContent?.includes('Skip'),
      )) {
        skipBtn.click();
      }
      sentBeforeSyncHandle.setNote('Already delivered note');
      fakeParent.postMessage.mockClear();
      sentBeforeSyncEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const sbsReply1 = fakeParent.postMessage.mock.calls
        .map((call) => call[0] as { type?: string; nonce?: string })
        .find((m) => m?.type === 'river-pilot.reply');
      // 1. `sent` ack arrives BEFORE any `decisions.sync`:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.ack', status: 'sent', nonce: sbsReply1!.nonce },
        }),
      );
      expect(sentBeforeSyncHandle.getValues().status).toBe('answered');
      // 2. First skipped `decisions.sync` arrives AFTER `sent` ack:
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-sbs-1`,
                title: 'Gate A?',
                question: 'Gate A?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
              {
                needId: `decision:${owner.id}:q-sbs-2`,
                title: 'Gate B?',
                question: 'Gate B?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
            ],
          },
        }),
      );
      // 3. `a2` is later refused (`open` sync): card reopens AND preserves `noteDelivered: true`!
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: {
            type: 'river-pilot.decisions.sync',
            decisions: [
              {
                needId: `decision:${owner.id}:q-sbs-1`,
                title: 'Gate A?',
                question: 'Gate A?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'skipped',
                answer: { selected: [], text: '', skipped: true },
              },
              {
                needId: `decision:${owner.id}:q-sbs-2`,
                title: 'Gate B?',
                question: 'Gate B?',
                options: ['Yes', 'No'],
                referencesBrief: true,
                state: 'open',
              },
            ],
          },
        }),
      );
      expect(sentBeforeSyncHandle.getValues().status).toBe('open');
      fakeParent.postMessage.mockClear();
      sentBeforeSyncEl.querySelector<HTMLButtonElement>('.rp-btn-primary')!.click();
      const sbsReply2 = fakeParent.postMessage.mock.calls
        .map(
          (call) =>
            call[0] as {
              type?: string;
              data?: { completedQuestionIds?: string[]; noteDelivered?: boolean };
            },
        )
        .find((m) => m?.type === 'river-pilot.reply');
      expect(sbsReply2?.data?.completedQuestionIds).toEqual(['a1']);
      expect(sbsReply2?.data?.noteDelivered).toBe(true);

      // An unrelated resolved Yes/No decision on the same thread must NOT mark a
      // freshly opened brief card Answered when question texts differ.
      const unrelatedEl = document.createElement('div');
      mountRoot.append(unrelatedEl);
      const unrelatedHandle = rp.mountQuestions(unrelatedEl, {
        id: 'unrelated-yn-card',
        questions: [{ id: 'q1', question: 'Proceed with deploy?', options: ['Yes', 'No'] }],
      });
      const unrelatedResolvedEntries = buildDecisionSyncEntries(BRIEF_UUID, owner.id, [
        makeDecisionNeed({
          id: `decision:${owner.id}:q-old-bucket`,
          questionId: 'q-old-bucket',
          title: 'Delete the old bucket?',
          context: 'Unrelated cleanup decision',
          resolved: true,
          resolvedAt: '2026-12-08T21:00:00Z',
          resolution: 'answered',
          question: undefined,
          declaration: {
            kind: 'decision',
            title: 'Delete the old bucket?',
            question: 'Delete the old bucket?',
            options: ['Yes', 'No'],
          },
          answer: { selected: ['Yes'], text: '' },
        }),
      ]);
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.decisions.sync', decisions: unrelatedResolvedEntries },
        }),
      );
      expect(unrelatedHandle.getValues().status).toBe('open');
      expect(unrelatedEl.querySelector('.rp-question-answered')).toBeNull();

      // Dismissed / skipped on Decision Card hydrates an unopened brief as Skipped.
      const ignoredEl = document.createElement('div');
      mountRoot.append(ignoredEl);
      const ignoredHandle = rp.mountQuestions(ignoredEl, {
        id: 'ignored-brief-card',
        questions: [{ id: 'q1', question: 'Freeze schema?', options: ['Yes', 'No'] }],
      });
      const dismissedEntries = buildDecisionSyncEntries(BRIEF_UUID, owner.id, [
        makeDecisionNeed({
          id: `decision:${owner.id}:q-dismissed`,
          questionId: 'q-dismissed',
          title: '[DB][decision][P2] Freeze schema?',
          context: `See brief:${BRIEF_UUID.slice(0, 8)} for schema freeze details`,
          dismissed: true,
          question: {
            ...openNeed.question!,
            id: 'q-dismissed',
            request: {
              id: 'q-dismissed',
              question: true,
              blocking: false,
              questions: [{ id: 'qf-d', question: '[DB][decision][P2] Freeze schema?', options: ['Yes', 'No'] }],
            },
          },
        }),
      ]);
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeParent as unknown as MessageEventSource,
          data: { type: 'river-pilot.decisions.sync', decisions: dismissedEntries },
        }),
      );
      expect(ignoredHandle.getValues().status).toBe('skipped');
      expect(ignoredEl.querySelector('.rp-question-answered')?.textContent).toContain('Skipped');
    } finally {
      mountRoot.remove();
      localStorage.removeItem('rp-questions');
      delete (window as unknown as Record<string, unknown>).RiverPilotBrief;
      if (origParent) Object.defineProperty(window, 'parent', origParent);
      else delete (window as unknown as Record<string, unknown>).parent;
    }
  });

  it('Direction 2: Send and Ignore in a brief close linked open Decision Cards via native IPC without duplicate outbox messages, while unlinked and mixed cards still route brief-only questions to outbox', async () => {
    const answerSpy = vi.fn(async () => 'ans-id-1');
    const actSpy = vi.fn(async () => undefined);
    const openNeed = makeDecisionNeed();
    const legacyNeed = makeDecisionNeed({
      id: `decision:${owner.id}:legacy-1`,
      questionId: undefined,
      question: undefined,
      legacy: true,
      title: 'Legacy decision to ignore',
      context: `Legacy card referencing brief:${BRIEF_UUID.slice(0, 8)}`,
    });

    vi.mocked(workflow).mockImplementation((_tid, op) => {
      if (op === 'resolved_decisions') return Promise.resolve([]);
      return new Promise(() => {});
    });

    await act(async () => {
      root.render(
        <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
          <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
            <RichHtmlBrief
              briefId={BRIEF_UUID}
              html={`<!DOCTYPE html><html><body>Brief</body></html>`}
              title="Rollout Decision"
              pageReplies={true}
              replyTarget={{ threadId: owner.id, locked: false }}
              needsHuman={[openNeed, legacyNeed]}
            />
          </DaemonCapabilities.Provider>
        </Actions.Provider>,
      );
    });

    const iframe = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const session = openedSessions[openedSessions.length - 1].session;
    const acks: unknown[] = [];
    vi.spyOn(iframe.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
      acks.push(msg);
    });
    iframe.focus();

    // 2a. Send on a linked decision card requires trusted host UI confirmation showing
    // the exact decision title, mapped option, and note text — calling neither `actions.answer`
    // nor `submitOutbox` until the user clicks Confirm; once confirmed, calls `actions.answer`,
    // skips duplicate `submitOutbox`, and acks `sent` immediately.
    submitOutbox.mockClear();
    const t0 = Date.now();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session, at: t0 });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframe.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'send',
            nonce: 'rpb:linked-send:1',
            text: 'Option A: Canary rollout\nAdditional note: Start at 5%',
            data: {
              action: 'send',
              cardId: 'rollout-decision',
              briefQuestionCount: 1,
              answers: [
                {
                  id: 'mode',
                  question: 'Which rollout mode should we use?',
                  options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
                  selected: ['Option A: Canary rollout'],
                },
              ],
              note: 'Start at 5%',
            },
          },
        }),
      );
    });
    expect(answerSpy).not.toHaveBeenCalled();
    expect(submitOutbox).not.toHaveBeenCalled();
    const confirmBar = container.querySelector('.html-preview-decision-confirm');
    expect(confirmBar?.textContent).toContain('Which rollout mode should we use?');
    expect(confirmBar?.textContent).toContain('A (Recommended — lowest risk): Canary rollout');
    expect(confirmBar?.textContent).toContain('Start at 5%');
    await act(async () => {
      confirmBar!.querySelector<HTMLButtonElement>('button.primary')!.click();
    });
    expect(answerSpy).toHaveBeenCalledTimes(1);
    expect(answerSpy).toHaveBeenCalledWith(owner.id, 'q-item-1', {
      'q-field-1': {
        selected: ['A (Recommended — lowest risk): Canary rollout'],
        text: 'Start at 5%',
      },
    });
    expect(submitOutbox).not.toHaveBeenCalled();
    expect(acks).toContainEqual(
      expect.objectContaining({
        type: 'river-pilot.ack',
        status: 'sent',
        nonce: 'rpb:linked-send:1',
      }),
    );

    // 2b. Ignore on a linked decision card also requires trusted confirmation, then calls
    // `actions.answer` with `skipped: true` (and `dismiss_need` for a legacy card) without
    // calling `submitOutbox`.
    answerSpy.mockClear();
    actSpy.mockClear();
    submitOutbox.mockClear();
    acks.length = 0;
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframe.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'ignore',
            nonce: 'rpb:linked-ignore:1',
            text: 'Ignored: Which rollout mode should we use?',
            data: {
              action: 'ignore',
              skipped: true,
              cardId: 'rollout-decision',
              briefQuestionCount: 1,
              questions: ['Which rollout mode should we use?'],
              items: [
                {
                  id: 'mode',
                  question: 'Which rollout mode should we use?',
                  options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
                },
              ],
            },
          },
        }),
      );
    });
    expect(answerSpy).not.toHaveBeenCalled();
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
        .click();
    });
    expect(answerSpy).toHaveBeenCalledTimes(1);
    expect(answerSpy).toHaveBeenCalledWith(owner.id, 'q-item-1', {
      'q-field-1': { selected: [], text: '', skipped: true },
    });
    expect(submitOutbox).not.toHaveBeenCalled();
    expect(acks).toContainEqual(
      expect.objectContaining({
        type: 'river-pilot.ack',
        status: 'sent',
        nonce: 'rpb:linked-ignore:1',
      }),
    );

    // Legacy decision card Ignore uses `dismiss_need` after confirmation.
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframe.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'ignore',
            nonce: 'rpb:legacy-ignore:1',
            text: 'Ignored: Legacy decision to ignore',
            data: {
              action: 'ignore',
              skipped: true,
              cardId: 'legacy-card',
              questions: ['Legacy decision to ignore'],
            },
          },
        }),
      );
    });
    await act(async () => {
      container
        .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
        .click();
    });
    expect(actSpy).toHaveBeenCalledWith({
      action: 'dismiss_need',
      id: owner.id,
      need: legacyNeed.id,
      version: legacyNeed.version,
    });
    expect(submitOutbox).not.toHaveBeenCalled();

    // 2c. Mixed multi-question brief card (1 linked open decision + 1 unlinked brief-only question):
    // confirms BOTH the linked decision answer and the brief reply, resolves the matched decision
    // via `actions.answer` FIRST, then sends ONLY the unlinked brief-only question via `submitOutbox`.
    // If `submitOutbox` fails, retrying from INSIDE THE BRIEF (same nonce, even when `openNeed`
    // is no longer open) sends ONLY the unlinked brief-only question and NEVER duplicates `mode`!
    answerSpy.mockClear();
    submitOutbox.mockClear();
    submitOutbox.mockRejectedValueOnce(new Error('transient outbox error'));
    acks.length = 0;
    const mixedPayload = {
      type: 'river-pilot.reply',
      action: 'send',
      nonce: 'rpb:mixed:1',
      text: 'Which rollout mode should we use?: Option B: Full cutover now\nBrief-only follow-up?: Add chart',
      data: {
        action: 'send',
        cardId: 'mixed-card',
        briefQuestionCount: 2,
        answers: [
          {
            id: 'mode',
            question: 'Which rollout mode should we use?',
            options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
            selected: ['Option B: Full cutover now'],
          },
          {
            id: 'extra',
            question: 'Brief-only follow-up?',
            selected: [],
            text: 'Add chart',
          },
        ],
      },
    };
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: iframe.contentWindow,
          origin: 'null',
          data: mixedPayload,
        }),
      );
    });
    const mixedConfirm = container.querySelector('.html-preview-decision-confirm');
    expect(mixedConfirm?.textContent).toContain('B: Full cutover now');
    expect(mixedConfirm?.textContent).toContain('Add chart');
    await act(async () => {
      mixedConfirm!.querySelector<HTMLButtonElement>('button.primary')!.click();
    });
    expect(answerSpy).toHaveBeenCalledTimes(1);
    expect(answerSpy).toHaveBeenCalledWith(owner.id, 'q-item-1', {
      'q-field-1': { selected: ['B: Full cutover now'], text: '' },
    });
    expect(submitOutbox).toHaveBeenCalledTimes(1);
    const mixedSubmission = submitOutbox.mock.calls[0]?.[0] as unknown as {
      prompt: string;
      page?: { text: string; data?: { answers?: Array<{ id: string }> } };
    };
    expect(mixedSubmission.prompt).toContain('Add chart');
    expect(mixedSubmission.prompt).not.toContain('Full cutover now');
    expect(mixedSubmission.page?.data?.answers?.map((a) => a.id)).toEqual(['extra']);

    // Retry from INSIDE THE BRIEF after `openNeed` has already closed (and after an in-memory
    // cache reset simulating reload): only `extra` goes to `submitOutbox`, never `mode`!
    resetNonceAckCacheForTest();
    submitOutbox.mockClear();
    submitOutbox.mockResolvedValueOnce(undefined);
    await act(async () => {
      root.render(
        <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
          <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
            <RichHtmlBrief
              briefId={BRIEF_UUID}
              html={`<!DOCTYPE html><html><body>Brief</body></html>`}
              title="Rollout Decision"
              pageReplies={true}
              replyTarget={{ threadId: owner.id, locked: false }}
              needsHuman={[]}
            />
          </DaemonCapabilities.Provider>
        </Actions.Provider>,
      );
    });
    const retryFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const retrySession = openedSessions[openedSessions.length - 1].session;
    retryFrame.focus();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: retrySession, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: retryFrame.contentWindow,
          origin: 'null',
          data: mixedPayload,
        }),
      );
    });
    expect(answerSpy).toHaveBeenCalledTimes(1);
    expect(submitOutbox).toHaveBeenCalledTimes(1);
    const retriedSubmission = submitOutbox.mock.calls[0]?.[0] as unknown as {
      prompt: string;
      page?: { text: string; data?: { answers?: Array<{ id: string }> } };
    };
    expect(retriedSubmission.prompt).toContain('Add chart');
    expect(retriedSubmission.prompt).not.toContain('Full cutover now');
    expect(retriedSubmission.page?.data?.answers?.map((a) => a.id)).toEqual(['extra']);

    // Even with an existing reply-only `Always` grant now saved for this brief, another linked
    // decision submission STILL requires trusted host confirmation (cannot silently forge answers).
    await act(async () => {
      root.render(
        <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
          <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
            <RichHtmlBrief
              briefId={BRIEF_UUID}
              html={`<!DOCTYPE html><html><body>Brief</body></html>`}
              title="Rollout Decision"
              pageReplies={true}
              replyTarget={{ threadId: owner.id, locked: false }}
              needsHuman={[openNeed]}
            />
          </DaemonCapabilities.Provider>
        </Actions.Provider>,
      );
    });
    const grantedFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const grantedSession = openedSessions[openedSessions.length - 1].session;
    grantedFrame.focus();
    answerSpy.mockClear();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: grantedSession, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: grantedFrame.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'send',
            nonce: 'rpb:granted-still-confirms:1',
            text: 'Option B: Full cutover now',
            data: {
              action: 'send',
              cardId: 'rollout-decision',
              briefQuestionCount: 1,
              answers: [
                {
                  id: 'mode',
                  question: 'Which rollout mode should we use?',
                  options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
                  selected: ['Option B: Full cutover now'],
                },
              ],
            },
          },
        }),
      );
    });
    expect(answerSpy).not.toHaveBeenCalled();
    expect(container.querySelector('.html-preview-decision-confirm')).not.toBeNull();
    // Cancel dismisses without calling `actions.answer`.
    await act(async () => {
      container
        .querySelectorAll<HTMLButtonElement>('.html-preview-decision-confirm button')[1]!
        .click();
    });
    expect(answerSpy).not.toHaveBeenCalled();

    // 2d. Rate-limiting applies to linked sends too (5 replies/min already used by 2a..2c+retry),
    // and once the window clears, an unlinked brief-only `<section data-rp-questions>`
    // continues using `submitOutbox` unchanged.
    await act(async () => {
      root.render(
        <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
          <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
            <RichHtmlBrief
              briefId={BRIEF_UUID}
              html={`<!DOCTYPE html><html><body>Brief</body></html>`}
              title="Rollout Decision"
              pageReplies={true}
              replyTarget={{ threadId: owner.id, locked: false }}
              needsHuman={[]}
            />
          </DaemonCapabilities.Provider>
        </Actions.Provider>,
      );
    });
    const unlinkedFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const unlinkedSession = openedSessions[openedSessions.length - 1].session;
    const unlinkedAcks: unknown[] = [];
    vi.spyOn(unlinkedFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
      unlinkedAcks.push(msg);
    });
    unlinkedFrame.focus();
    answerSpy.mockClear();
    submitOutbox.mockClear();
    // 6th send inside the same 60s window is rate-limited.
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session: unlinkedSession, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: unlinkedFrame.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'send',
            nonce: 'rpb:rate-limited:1',
            text: 'Keep table layout',
            data: {
              action: 'send',
              cardId: 'brief-only-card',
              briefQuestionCount: 1,
              answers: [
                {
                  id: 'layout',
                  question: 'Preferred chart layout?',
                  options: ['Keep table layout', 'Stacked bars'],
                  selected: ['Keep table layout'],
                },
              ],
            },
          },
        }),
      );
    });
    expect(submitOutbox).not.toHaveBeenCalled();
    expect(unlinkedAcks).toContainEqual(
      expect.objectContaining({
        type: 'river-pilot.ack',
        status: 'limited',
        nonce: 'rpb:rate-limited:1',
      }),
    );

    const afterWindow = Date.now() + 65_000;
    const nowSpy = vi.spyOn(Date, 'now').mockReturnValue(afterWindow);
    try {
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: unlinkedSession, at: afterWindow });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: unlinkedFrame.contentWindow,
            origin: 'null',
            data: {
              type: 'river-pilot.reply',
              action: 'send',
              nonce: 'rpb:unlinked:1',
              text: 'Keep table layout',
              data: {
                action: 'send',
                cardId: 'brief-only-card',
                briefQuestionCount: 1,
                answers: [
                  {
                    id: 'layout',
                    question: 'Preferred chart layout?',
                    options: ['Keep table layout', 'Stacked bars'],
                    selected: ['Keep table layout'],
                  },
                ],
              },
            },
          }),
        );
      });
    } finally {
      nowSpy.mockRestore();
    }
    expect(answerSpy).not.toHaveBeenCalled();
    expect(submitOutbox).toHaveBeenCalledTimes(1);

    // 2e. Mixed card resend after linked-answer refusal (`completedQuestionIds: ['extra']`):
    // skips already-delivered brief-only `extra` and resolves ONLY the linked decision via `actions.answer`
    // without calling `submitOutbox` a second time.
    await act(async () => {
      root.render(
        <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
          <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
            <RichHtmlBrief
              briefId={BRIEF_UUID}
              html={`<!DOCTYPE html><html><body>Brief</body></html>`}
              title="Rollout Decision"
              pageReplies={true}
              replyTarget={{ threadId: owner.id, locked: false }}
              needsHuman={[openNeed]}
            />
          </DaemonCapabilities.Provider>
        </Actions.Provider>,
      );
    });
    const mixedRetryFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
    const mixedRetrySession = openedSessions[openedSessions.length - 1].session;
    mixedRetryFrame.focus();
    submitOutbox.mockClear();
    answerSpy.mockClear();
    const afterWindow2 = afterWindow + 1_000;
    const nowSpy2 = vi.spyOn(Date, 'now').mockReturnValue(afterWindow2);
    try {
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: mixedRetrySession, at: afterWindow2 });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: mixedRetryFrame.contentWindow,
            origin: 'null',
            data: {
              ...mixedPayload,
              nonce: 'rpb:mixed-refused-retry:1',
              data: {
                ...mixedPayload.data,
                completedQuestionIds: ['extra'],
              },
            },
          }),
        );
      });
      await act(async () => {
        container
          .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
          .click();
      });
    } finally {
      nowSpy2.mockRestore();
    }
    expect(answerSpy).toHaveBeenCalledTimes(1);
    expect(submitOutbox).not.toHaveBeenCalled();

    // 2f. Progress invalidation on refusal: when a mixed submission's native answer reached
    // local outbox (`mode` recorded in `completedLinkedQuestions`), the chat reply failed,
    // AND the owning host later refused `mode` (so `openNeed` remains open & unheld in
    // `needsHuman`), retrying the same nonce invalidates `mode`'s stale progress so BOTH
    // `mode` (via `actions.answer` after confirmation) AND `extra` (via `submitOutbox`) retry!
    const afterWindow3 = afterWindow2 + 65_000;
    const nowSpy3 = vi.spyOn(Date, 'now').mockReturnValue(afterWindow3);
    try {
      let rejectDeferredOutbox!: (err: Error) => void;
      submitOutbox.mockClear();
      answerSpy.mockClear();
      submitOutbox.mockImplementationOnce(
        () =>
          new Promise<undefined>((_resolve, reject) => {
            rejectDeferredOutbox = reject;
          }),
      );
      const refusalRetryPayload = {
        ...mixedPayload,
        nonce: 'rpb:refused-progress-invalidation:1',
      };
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: mixedRetrySession, at: afterWindow3 });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: mixedRetryFrame.contentWindow,
            origin: 'null',
            data: refusalRetryPayload,
          }),
        );
      });
      await act(async () => {
        container
          .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
          .click();
      });
      expect(answerSpy).toHaveBeenCalledTimes(1);
      await act(async () => {
        rejectDeferredOutbox(new Error('chat outbox failed'));
      });
      // `openNeed` is still open & unheld (owning host refused the native answer).
      // Same-nonce retry MUST invalidate `mode` progress and ask confirmation for `mode` again!
      answerSpy.mockClear();
      submitOutbox.mockClear();
      submitOutbox.mockResolvedValueOnce(undefined);
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: mixedRetrySession, at: afterWindow3 });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: mixedRetryFrame.contentWindow,
            origin: 'null',
            data: refusalRetryPayload,
          }),
        );
      });
      const retryConfirm = container.querySelector('.html-preview-decision-confirm');
      expect(retryConfirm).not.toBeNull();
      await act(async () => {
        retryConfirm!.querySelector<HTMLButtonElement>('button.primary')!.click();
      });
      expect(answerSpy).toHaveBeenCalledTimes(1);
      expect(submitOutbox).toHaveBeenCalledTimes(1);

      // 2g. Host Retry button + reload recovery:
      // (i) When `actions.answer` wrote to local outbox, `submitOutbox` failed, AND `openNeed`
      //     was refused (still open & unheld), clicking the host Retry button MUST re-run BOTH
      //     `actions.answer` and `submitOutbox`.
      answerSpy.mockClear();
      submitOutbox.mockClear();
      submitOutbox.mockRejectedValueOnce(new Error('transient chat save failure'));
      const hostRetryPayload = {
        ...mixedPayload,
        nonce: 'rpb:host-retry-refused:1',
      };
      await act(async () => {
        deliverPagePreview({ kind: 'interact', session: mixedRetrySession, at: afterWindow3 });
        window.dispatchEvent(
          new MessageEvent('message', {
            source: mixedRetryFrame.contentWindow,
            origin: 'null',
            data: hostRetryPayload,
          }),
        );
      });
      await act(async () => {
        container
          .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
          .click();
      });
      expect(answerSpy).toHaveBeenCalledTimes(1);
      expect(submitOutbox).toHaveBeenCalledTimes(1);
      // Click the host Retry button while `openNeed` is still open & unheld (refused):
      answerSpy.mockClear();
      submitOutbox.mockClear();
      submitOutbox.mockResolvedValueOnce(undefined);
      await act(async () => {
        container
          .querySelector<HTMLButtonElement>('.html-preview-notice[role="alert"] button.link')!
          .click();
      });
      expect(answerSpy).toHaveBeenCalledTimes(1);
      expect(submitOutbox).toHaveBeenCalledTimes(1);

      // (ii) Reload recovery when chat half succeeded in outbox (`state: 'waiting'`) while the
      //      linked decision is still open/refused: reopening the brief MUST replay `failed`
      //      (never `sent`) so the card stays open, and retrying the same nonce only re-runs
      //      `actions.answer` without resending `submitOutbox`!
      const rawLedger = JSON.parse(
        localStorage.getItem('river-pilot-brief-ack-ledger') ?? '{}',
      ) as {
        acks?: Record<string, unknown[]>;
        pending?: Record<string, unknown[]>;
        linked?: Record<string, unknown[]>;
      };
      const reloadNonce = 'rpb:reload-mixed-partial:1';
      const reloadReqId = 'req-reload-mixed-1';
      const docKey = Object.keys(rawLedger.acks ?? {})[0]!;
      rawLedger.pending = {
        ...(rawLedger.pending ?? {}),
        [docKey]: [
          {
            nonce: reloadNonce,
            requestId: reloadReqId,
            linkedNeeds: [{ needId: openNeed.id, questionItemId: 'q-item-1' }],
          },
        ],
      };
      localStorage.setItem('river-pilot-brief-ack-ledger', JSON.stringify(rawLedger));
      resetNonceAckCacheForTest();
      outboxSnapshotMock.mockReturnValue([
        {
          item: {
            id: reloadReqId,
            threadId: owner.id,
            prompt: 'From Rollout Decision: Add chart',
            skills: [],
            attachments: [],
            delivery: 'steer',
          },
          state: 'waiting',
        } as unknown as ReturnType<typeof outboxSnapshotMock>[number],
      ]);
      try {
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[openNeed]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        const reloadedFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const reloadedSession = openedSessions[openedSessions.length - 1].session;
        const reloadAcks: unknown[] = [];
        vi.spyOn(reloadedFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
          reloadAcks.push(msg);
        });
        await act(async () => {
          window.dispatchEvent(
            new MessageEvent('message', {
              source: reloadedFrame.contentWindow,
              origin: 'null',
              data: { type: 'river-pilot.ack.sync.request' },
            }),
          );
        });
        expect(reloadAcks).toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'failed',
            nonce: reloadNonce,
          }),
        );
        expect(reloadAcks).not.toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'sent',
            nonce: reloadNonce,
          }),
        );
        // Retrying the same nonce after reopen re-runs ONLY `actions.answer` (no duplicate chat!).
        reloadedFrame.focus();
        answerSpy.mockClear();
        submitOutbox.mockClear();
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: reloadedSession, at: afterWindow3 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: reloadedFrame.contentWindow,
              origin: 'null',
              data: {
                ...mixedPayload,
                nonce: reloadNonce,
              },
            }),
          );
        });
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
            .click();
        });
        expect(answerSpy).toHaveBeenCalledTimes(1);
        expect(submitOutbox).not.toHaveBeenCalled();

        // (iii) Crash recovery of a completed `sent` ack whose linked decision was later refused:
        // `replayAndSync` revalidates `ack.linkedNeeds` and downgrades `'sent'` -> `'failed'`
        // so a reopened brief never displays a refused decision as Answered!
        const completedLedger = JSON.parse(
          localStorage.getItem('river-pilot-brief-ack-ledger') ?? '{}',
        ) as {
          acks?: Record<string, unknown[]>;
          pending?: Record<string, unknown[]>;
          linked?: Record<string, unknown[]>;
        };
        const crashNonce = 'rpb:crash-after-sent-ack:1';
        completedLedger.acks = {
          ...(completedLedger.acks ?? {}),
          [docKey]: [
            {
              status: 'sent',
              nonce: crashNonce,
              linkedNeeds: [{ needId: openNeed.id, questionItemId: 'q-item-1' }],
              chatDelivered: true,
            },
          ],
        };
        localStorage.setItem('river-pilot-brief-ack-ledger', JSON.stringify(completedLedger));
        resetNonceAckCacheForTest();
        // Simulate outbox already pruned after chat delivery: `chatDelivered: true` on the
        // downgraded ack MUST still prevent duplicating `submitOutbox` on retry!
        outboxSnapshotMock.mockReturnValue([]);
        const crashAcks: unknown[] = [];
        vi.spyOn(reloadedFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
          crashAcks.push(msg);
        });
        await act(async () => {
          window.dispatchEvent(
            new MessageEvent('message', {
              source: reloadedFrame.contentWindow,
              origin: 'null',
              data: { type: 'river-pilot.ack.sync.request' },
            }),
          );
        });
        expect(crashAcks).toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'failed',
            nonce: crashNonce,
          }),
        );
        expect(crashAcks).not.toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'sent',
            nonce: crashNonce,
          }),
        );
        // Retrying after crash-downgrade with empty outbox ONLY re-runs `actions.answer` (no duplicate chat!).
        const afterWindow4 = afterWindow3 + 65_000;
        nowSpy3.mockReturnValue(afterWindow4);
        reloadedFrame.focus();
        answerSpy.mockClear();
        submitOutbox.mockClear();
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: reloadedSession, at: afterWindow4 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: reloadedFrame.contentWindow,
              origin: 'null',
              data: { ...mixedPayload, nonce: crashNonce },
            }),
          );
        });
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
            .click();
        });
        expect(answerSpy).toHaveBeenCalledTimes(1);
        expect(submitOutbox).not.toHaveBeenCalled();

        // (iv) Replaying the original mixed submission AFTER its native decision closed
        // must still hit the original-message `payloadKey` in `completedNonceAcks` and NOT
        // send a duplicate chat submission!
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        const replayClosedFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const replayClosedSession = openedSessions[openedSessions.length - 1].session;
        replayClosedFrame.focus();
        answerSpy.mockClear();
        submitOutbox.mockClear();
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: replayClosedSession, at: afterWindow4 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: replayClosedFrame.contentWindow,
              origin: 'null',
              data: { ...mixedPayload, nonce: crashNonce },
            }),
          );
        });
        expect(answerSpy).not.toHaveBeenCalled();
        expect(submitOutbox).not.toHaveBeenCalled();

        // (v) Stale confirmation conflict: user submits Option A from the brief, leaves the
        // confirmation stripe pending, then answers Option B through Needs you (closing/resolving
        // `openNeed` with B). Clicking Confirm on the stale stripe must dismiss (NOT ack `sent`
        // for A and NOT call `actions.answer`)!
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[openNeed]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        const staleFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const staleSession = openedSessions[openedSessions.length - 1].session;
        const staleAcks: unknown[] = [];
        vi.spyOn(staleFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
          staleAcks.push(msg);
        });
        staleFrame.focus();
        answerSpy.mockClear();
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: staleSession, at: afterWindow4 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: staleFrame.contentWindow,
              origin: 'null',
              data: {
                type: 'river-pilot.reply',
                action: 'send',
                nonce: 'rpb:stale-confirm:1',
                text: 'Option A: Canary rollout',
                data: {
                  action: 'send',
                  cardId: 'rollout-decision',
                  briefQuestionCount: 1,
                  answers: [
                    {
                      id: 'mode',
                      question: 'Which rollout mode should we use?',
                      options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
                      selected: ['Option A: Canary rollout'],
                    },
                  ],
                },
              },
            }),
          );
        });
        expect(container.querySelector('.html-preview-decision-confirm')).not.toBeNull();
        // Before user clicks Confirm, Needs you resolves `openNeed` with Option B instead!
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[
                    {
                      ...openNeed,
                      resolved: true,
                      resolution: 'answered',
                      question: undefined,
                      answer: { selected: ['B: Full cutover now'], text: '' },
                    },
                  ]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        // Clicking Confirm on the stale A stripe must dismiss (NOT ack `sent` for A).
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
            .click();
        });
        expect(answerSpy).not.toHaveBeenCalled();
        expect(staleAcks).toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'dismissed',
            nonce: 'rpb:stale-confirm:1',
          }),
        );
        expect(staleAcks).not.toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'sent',
            nonce: 'rpb:stale-confirm:1',
          }),
        );

        // (vi) Partial retry with modified `completedQuestionIds` and shortened summary `text`:
        // `stableReplyPayloadKey` keeps the same ledger identity so `chatDelivered: true`
        // recorded on a failed mixed attempt prevents duplicating `submitOutbox` on retry!
        const partialRetryNonce = 'rpb:partial-stable-key:1';
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[openNeed]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        const stableFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const stableSession = openedSessions[openedSessions.length - 1].session;
        stableFrame.focus();
        // Record a prior failed attempt where chat succeeded (`chatDelivered: true`) under the
        // original mixed payload, then retry with added `completedQuestionIds` and shortened text:
        const afterWindow5 = afterWindow4 + 65_000;
        nowSpy3.mockReturnValue(afterWindow5);
        answerSpy.mockClear();
        submitOutbox.mockClear();
        submitOutbox.mockResolvedValueOnce(undefined);
        // Simulate attempt 1 succeeding on `submitOutbox` and persisting `chatDelivered: true`
        // before retrying with `completedQuestionIds: []` / shortened summary text:
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: stableSession, at: afterWindow5 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: stableFrame.contentWindow,
              origin: 'null',
              data: { ...mixedPayload, nonce: partialRetryNonce },
            }),
          );
        });
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
            .click();
        });
        expect(answerSpy).toHaveBeenCalledTimes(1);
        expect(submitOutbox).toHaveBeenCalledTimes(1);
        // Now downgrade the ack to `failed` (as if `openNeed` was later refused) and retry with
        // a shortened summary `text` + `completedQuestionIds: ['other']` on the same nonce:
        const ledgerAfter = JSON.parse(
          localStorage.getItem('river-pilot-brief-ack-ledger') ?? '{}',
        ) as { acks?: Record<string, Array<{ nonce?: string; status?: string }>> };
        for (const ack of ledgerAfter.acks?.[docKey] ?? []) {
          if (ack.nonce === partialRetryNonce) ack.status = 'failed';
        }
        localStorage.setItem('river-pilot-brief-ack-ledger', JSON.stringify(ledgerAfter));
        resetNonceAckCacheForTest();
        answerSpy.mockClear();
        submitOutbox.mockClear();
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: stableSession, at: afterWindow5 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: stableFrame.contentWindow,
              origin: 'null',
              data: {
                ...mixedPayload,
                nonce: partialRetryNonce,
                text: 'Option B: Full cutover now',
                data: {
                  ...mixedPayload.data,
                  completedQuestionIds: ['other'],
                },
              },
            }),
          );
        });
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
            .click();
        });
        expect(answerSpy).toHaveBeenCalledTimes(1);
        expect(submitOutbox).not.toHaveBeenCalled();

        // (vii) Re-declared decision (same `needId`, NEW `question.id` `'q-item-redeclared'`):
        // a completed `sent` ack for the OLD `questionItemId: 'q-item-1'` must NOT be downgraded!
        const redeclaredNeed: NeedsHuman = {
          ...openNeed,
          version: 'q-item-redeclared',
          itemId: 'q-item-redeclared',
          questionId: 'q-item-redeclared',
          question: {
            ...openNeed.question!,
            id: 'q-item-redeclared',
          },
        };
        const redeclNonce = 'rpb:redeclared-stays-sent:1';
        const redeclLedger = JSON.parse(
          localStorage.getItem('river-pilot-brief-ack-ledger') ?? '{}',
        ) as { acks?: Record<string, unknown[]> };
        redeclLedger.acks = {
          ...(redeclLedger.acks ?? {}),
          [docKey]: [
            {
              status: 'sent',
              nonce: redeclNonce,
              linkedNeeds: [{ needId: openNeed.id, questionItemId: 'q-item-1' }],
            },
          ],
        };
        localStorage.setItem('river-pilot-brief-ack-ledger', JSON.stringify(redeclLedger));
        resetNonceAckCacheForTest();
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[redeclaredNeed]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        const redeclFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const redeclAcks: unknown[] = [];
        vi.spyOn(redeclFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
          redeclAcks.push(msg);
        });
        await act(async () => {
          window.dispatchEvent(
            new MessageEvent('message', {
              source: redeclFrame.contentWindow,
              origin: 'null',
              data: { type: 'river-pilot.ack.sync.request' },
            }),
          );
        });
        expect(redeclAcks).toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'sent',
            nonce: redeclNonce,
          }),
        );

        // (viii) Nonce reuse with a DIFFERENT payload after A succeeded (`chatDelivered: true`):
        // if revised reply B fails to save, B MUST NOT inherit A's `chatDelivered: true`, so
        // retrying B actually calls `submitOutbox` instead of dropping B!
        const reuseNonce = 'rpb:reuse-diff-payload:1';
        const afterWindow6 = afterWindow5 + 65_000;
        nowSpy3.mockReturnValue(afterWindow6);
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        const reuseFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        reuseFrame.focus();
        const reuseSession = openedSessions[openedSessions.length - 1].session;
        submitOutbox.mockClear();
        submitOutbox.mockResolvedValueOnce(undefined);
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: reuseSession, at: afterWindow6 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: reuseFrame.contentWindow,
              origin: 'null',
              data: {
                type: 'river-pilot.reply',
                action: 'send',
                nonce: reuseNonce,
                text: 'Reply A',
                data: { action: 'send', cardId: 'brief-only-reuse', answers: [{ id: 'x', selected: ['A'] }] },
              },
            }),
          );
        });
        expect(submitOutbox).toHaveBeenCalledTimes(1);
        // Revised reply B reuses `reuseNonce` with DIFFERENT content and fails transiently:
        submitOutbox.mockClear();
        submitOutbox.mockRejectedValueOnce(new Error('save B failed'));
        const replyB = {
          type: 'river-pilot.reply',
          action: 'send',
          nonce: reuseNonce,
          text: 'Reply B',
          data: { action: 'send', cardId: 'brief-only-reuse', answers: [{ id: 'x', selected: ['B'] }] },
        };
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: reuseSession, at: afterWindow6 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: reuseFrame.contentWindow,
              origin: 'null',
              data: replyB,
            }),
          );
        });
        expect(submitOutbox).toHaveBeenCalledTimes(1);
        // Retrying B MUST still call `submitOutbox` (never inheriting A's `chatDelivered: true`)!
        submitOutbox.mockClear();
        submitOutbox.mockResolvedValueOnce(undefined);
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: reuseSession, at: afterWindow6 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: reuseFrame.contentWindow,
              origin: 'null',
              data: replyB,
            }),
          );
        });
        expect(submitOutbox).toHaveBeenCalledTimes(1);

        // (ix) Replacement while a failed mixed draft remains retryable: if `actions.answer`
        // saved locally, `submitOutbox` failed, then the host replaced `openNeed` with a new
        // version/question ID and refused the obsolete answer, clicking host Retry MUST treat
        // the draft as a stale conflict (dismissing without calling `actions.answer` or acking `sent`).
        const replaceRetryNonce = 'rpb:replaced-while-retryable:1';
        const afterWindow7 = afterWindow6 + 65_000;
        nowSpy3.mockReturnValue(afterWindow7);
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[openNeed]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        const replFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const replSession = openedSessions[openedSessions.length - 1].session;
        const replAcks: unknown[] = [];
        vi.spyOn(replFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
          replAcks.push(msg);
        });
        replFrame.focus();
        answerSpy.mockClear();
        submitOutbox.mockClear();
        submitOutbox.mockRejectedValueOnce(new Error('chat save failed'));
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: replSession, at: afterWindow7 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: replFrame.contentWindow,
              origin: 'null',
              data: { ...mixedPayload, nonce: replaceRetryNonce },
            }),
          );
        });
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
            .click();
        });
        expect(answerSpy).toHaveBeenCalledTimes(1);
        expect(submitOutbox).toHaveBeenCalledTimes(1);
        // Host replaces `openNeed` with a new version & question ID and refuses the old answer:
        const replacedNeed: NeedsHuman = {
          ...openNeed,
          version: 'q-item-replaced-v2',
          itemId: 'q-item-replaced-v2',
          questionId: 'q-item-replaced-v2',
          question: { ...openNeed.question!, id: 'q-item-replaced-v2' },
        };
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body>Brief</body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[replacedNeed]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        answerSpy.mockClear();
        submitOutbox.mockClear();
        replAcks.length = 0;
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-notice[role="alert"] button.link')!
            .click();
        });
        expect(answerSpy).not.toHaveBeenCalled();
        expect(submitOutbox).not.toHaveBeenCalled();
        expect(replAcks).toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'dismissed',
            nonce: replaceRetryNonce,
          }),
        );

        // (x) Authoritative conflict before host Retry: mixed draft queued Option B locally,
        // chat save failed, then another client answered Option A (resolving `openNeed` with A)
        // and B's refused outbox entry was cleared. Clicking host Retry MUST detect the
        // authoritative A resolution vs B and dismiss (NOT ack `sent` for B)!
        const conflictRetryNonce = 'rpb:conflict-after-refusal-cleanup:1';
        const afterWindow8 = afterWindow7 + 65_000;
        nowSpy3.mockReturnValue(afterWindow8);
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body><section data-rp-questions><script type="application/json">{"id":"mixed-card","questions":[{"id":"mode","question":"Which rollout mode should we use?","options":["Option A: Canary rollout","Option B: Full cutover now"]},{"id":"extra","question":"Brief-only follow-up?","options":["Add chart"]}]}</script></section></body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[openNeed]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        const conflictFrame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
        const conflictSession = openedSessions[openedSessions.length - 1].session;
        const conflictAcks: unknown[] = [];
        vi.spyOn(conflictFrame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
          conflictAcks.push(msg);
        });
        conflictFrame.focus();
        answerSpy.mockClear();
        submitOutbox.mockClear();
        submitOutbox.mockRejectedValueOnce(new Error('chat save failed'));
        await act(async () => {
          deliverPagePreview({ kind: 'interact', session: conflictSession, at: afterWindow8 });
          window.dispatchEvent(
            new MessageEvent('message', {
              source: conflictFrame.contentWindow,
              origin: 'null',
              data: { ...mixedPayload, nonce: conflictRetryNonce },
            }),
          );
        });
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-decision-confirm button.primary')!
            .click();
        });
        expect(answerSpy).toHaveBeenCalledTimes(1);
        // Another client resolves `openNeed` with Option A (not Option B!) and outbox is empty:
        await act(async () => {
          root.render(
            <Actions.Provider value={{ ...localActions, answer: answerSpy, act: actSpy }}>
              <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
                <RichHtmlBrief
                  briefId={BRIEF_UUID}
                  html={`<!DOCTYPE html><html><body><section data-rp-questions><script type="application/json">{"id":"mixed-card","questions":[{"id":"mode","question":"Which rollout mode should we use?","options":["Option A: Canary rollout","Option B: Full cutover now"]},{"id":"extra","question":"Brief-only follow-up?","options":["Add chart"]}]}</script></section></body></html>`}
                  title="Rollout Decision"
                  pageReplies={true}
                  replyTarget={{ threadId: owner.id, locked: false }}
                  needsHuman={[
                    {
                      ...openNeed,
                      resolved: true,
                      resolution: 'answered',
                      question: undefined,
                      answer: {
                        selected: ['A (Recommended — lowest risk): Canary rollout'],
                        text: 'Answered elsewhere',
                      },
                    },
                  ]}
                />
              </DaemonCapabilities.Provider>
            </Actions.Provider>,
          );
        });
        answerSpy.mockClear();
        submitOutbox.mockClear();
        conflictAcks.length = 0;
        await act(async () => {
          container
            .querySelector<HTMLButtonElement>('.html-preview-notice[role="alert"] button.link')!
            .click();
        });
        expect(answerSpy).not.toHaveBeenCalled();
        expect(submitOutbox).not.toHaveBeenCalled();
        expect(conflictAcks).toContainEqual(
          expect.objectContaining({
            type: 'river-pilot.ack',
            status: 'dismissed',
            nonce: conflictRetryNonce,
          }),
        );
      } finally {
        outboxSnapshotMock.mockReturnValue([]);
      }
    } finally {
      nowSpy3.mockRestore();
    }
  });

  it('links a decision card on another thread only when it names the brief by full ID, both ways', async () => {
    const STAFF = 'staff-thread';
    const briefHtml = `<!DOCTYPE html><html><body>
  <section data-rp-questions><script type="application/json">
    {"id": "rollout-decision", "questions": [{"id": "mode", "question": "Which rollout mode should we use?", "options": ["Option A: Canary rollout", "Option B: Full cutover now"]}]}
  </script></section>
</body></html>`;
    const base = makeDecisionNeed();
    const staffCard = (id: string, overrides: Partial<NeedsHuman> = {}): NeedsHuman => ({
      ...base,
      id: `decision:${STAFF}:${id}`,
      threadId: STAFF,
      threadTitle: 'Chief of Staff',
      version: id,
      itemId: id,
      questionId: id,
      context: `Trade-offs reviewed.\n\nDetails: [Rollout brief](brief:${BRIEF_UUID})`,
      question: {
        ...base.question!,
        id,
        threadId: STAFF,
        request: { ...base.question!.request!, id },
      },
      ...overrides,
    });
    const named = staffCard('staff-q-1');
    const prefixOnly = staffCard('staff-q-prefix', {
      context: `Details: brief:${BRIEF_UUID.slice(0, 8)}`,
    });
    const textOnly = staffCard('staff-q-text', { context: 'Same question, no brief named' });
    const multi = staffCard('staff-q-multi', {
      question: {
        ...named.question!,
        id: 'staff-q-multi',
        request: {
          id: 'staff-q-multi',
          question: true,
          blocking: false,
          questions: [
            { id: 'mq-1', question: 'Which rollout mode should we use?', options: ['A', 'B'] },
            { id: 'mq-2', question: 'Notify stakeholders?', options: ['Yes', 'No'] },
          ],
        },
      },
    });
    const sendMode = {
      action: 'send',
      cardId: 'rollout-decision',
      briefQuestionCount: 1,
      answers: [
        {
          id: 'mode',
          question: 'Which rollout mode should we use?',
          options: ['Option A: Canary rollout', 'Option B: Full cutover now'],
          selected: ['Option A: Canary rollout'],
        },
      ],
    };

    // Only the card naming the full ID links; a prefix, matching question text,
    // an explicit ID declared by the brief, or a multi-question item on another
    // thread does not.
    expect(buildDecisionSyncEntries(BRIEF_UUID, owner.id, [named])).toEqual([
      expect.objectContaining({ needId: named.id, state: 'open', referencesBrief: true }),
    ]);
    for (const unlinked of [prefixOnly, textOnly, multi]) {
      expect(buildDecisionSyncEntries(BRIEF_UUID, owner.id, [unlinked])).toEqual([]);
      expect(
        matchBriefSubmissionToOpenNeeds(BRIEF_UUID, owner.id, 'send', sendMode, [unlinked])
          ?.matchedCount,
      ).toBe(0);
    }
    expect(
      buildDecisionSyncEntries(BRIEF_UUID, owner.id, [textOnly], new Map(), new Set([textOnly.id])),
    ).toEqual([]);
    expect(
      matchBriefSubmissionToOpenNeeds(BRIEF_UUID, owner.id, 'send', sendMode, [textOnly, named])
        ?.resolutions,
    ).toEqual([expect.objectContaining({ kind: 'answer', questionItemId: 'staff-q-1' })]);

    const answered: NeedsHuman = {
      ...named,
      question: undefined,
      resolved: true,
      resolvedAt: '2026-12-09T22:10:00Z',
      resolution: 'answered',
      answer: { selected: ['A (Recommended — lowest risk): Canary rollout'], text: 'Start at 5%' },
    };
    let resolved: NeedsHuman[] = [];
    vi.mocked(workflow).mockImplementation((_tid, op) =>
      op === 'resolved_decisions' ? Promise.resolve(resolved) : new Promise(() => {}),
    );
    const answerSpy = vi.fn(async () => 'ans-staff-1');
    const render = (needsHuman: NeedsHuman[], key = 'live') =>
      act(async () => {
        root.render(
          <Actions.Provider value={{ ...localActions, answer: answerSpy }}>
            <DaemonCapabilities.Provider value={['page_reply', RICH_HTML_BRIEFS_CAPABILITY]}>
              <RichHtmlBrief
                key={key}
                briefId={BRIEF_UUID}
                html={briefHtml}
                title="Rollout Decision"
                pageReplies={true}
                replyTarget={{ threadId: owner.id, locked: false }}
                needsHuman={needsHuman}
              />
            </DaemonCapabilities.Provider>
          </Actions.Provider>,
        );
      });
    const posted: unknown[] = [];
    const watchFrame = () => {
      const frame = container.querySelector<HTMLIFrameElement>('iframe.html-preview')!;
      vi.spyOn(frame.contentWindow!, 'postMessage').mockImplementation((msg: unknown) => {
        posted.push(msg);
      });
      return frame;
    };
    const requestSync = (frame: HTMLIFrameElement) =>
      act(async () => {
        window.dispatchEvent(
          new MessageEvent('message', {
            source: frame.contentWindow,
            origin: 'null',
            data: { type: 'river-pilot.ack.sync.request' },
          }),
        );
      });
    const lastSync = () =>
      posted
        .filter(
          (m): m is { type: string; decisions: Array<Record<string, unknown>> } =>
            (m as { type?: string })?.type === 'river-pilot.decisions.sync',
        )
        .at(-1)?.decisions;

    // Card open on the staff thread: the brief shows it open, and asks the
    // daemon for resolved cards naming this brief.
    await render([named, textOnly, prefixOnly]);
    await requestSync(watchFrame());
    expect(lastSync()).toEqual([
      expect.objectContaining({ needId: named.id, state: 'open', referencesBrief: true }),
    ]);
    expect(workflow).toHaveBeenCalledWith(owner.id, 'resolved_decisions', { brief: BRIEF_UUID });

    // Answered on Needs you: the card leaves `needsHuman`, and the refresh
    // brings it back answered from the staff thread.
    resolved = [answered];
    await render([textOnly, prefixOnly]);
    expect(lastSync()).toEqual([
      expect.objectContaining({
        needId: named.id,
        state: 'answered',
        answer: {
          selected: ['A (Recommended — lowest risk): Canary rollout'],
          text: 'Start at 5%',
        },
      }),
    ]);

    // Cold open after a restart: only the daemon's resolved cards are left;
    // a resolved card naming just the prefix stays out.
    resetNonceAckCacheForTest();
    resolved = [
      answered,
      { ...prefixOnly, question: undefined, resolved: true, resolution: 'answered' },
    ];
    posted.length = 0;
    await render([], 'cold');
    await requestSync(watchFrame());
    expect(lastSync()).toEqual([expect.objectContaining({ needId: named.id, state: 'answered' })]);

    // A card on a thread another host owns is in that host's store. When a
    // linked host comes up while the brief is open, the brief asks it for its
    // cards on other threads (this window's daemon already answered as the
    // brief thread's owner), and drops its copy of the brief thread's own card.
    const onVm: NeedsHuman = {
      ...answered,
      id: 'decision:vm-thread:vm-q-1',
      threadId: 'vm-thread',
      itemId: 'vm-q-1',
      questionId: 'vm-q-1',
      version: 'vm-q-1',
    };
    vi.mocked(workflow).mockImplementation((_tid, op, input) => {
      if (op !== 'resolved_decisions') return new Promise(() => {});
      return Promise.resolve(
        (input as { host?: string }).host === 'vm-host'
          ? [onVm, { ...answered, id: 'decision:copy', threadId: owner.id }]
          : [],
      );
    });
    posted.length = 0;
    await render([], 'cross-host');
    await requestSync(watchFrame());
    expect(lastSync()).toBeUndefined();
    vi.mocked(workflow).mockClear();
    await act(async () => {
      setHostsForTest({
        self: { id: 'local-host', name: 'local' },
        hosts: [
          {
            id: 'vm-host',
            name: 'vm',
            state: 'connected',
            daemon: { capabilities: ['resolved_decisions'] },
          },
        ],
      });
    });
    expect(workflow).toHaveBeenCalledWith(owner.id, 'resolved_decisions', {
      brief: BRIEF_UUID,
      host: 'vm-host',
    });
    expect(workflow).not.toHaveBeenCalledWith(owner.id, 'resolved_decisions', {
      brief: BRIEF_UUID,
      host: 'local-host',
    });
    expect(lastSync()).toEqual([expect.objectContaining({ needId: onVm.id, state: 'answered' })]);
    // A brief on a linked host's thread: the plain call goes to that host, so
    // this window's daemon is asked for its own cards on other threads.
    peerThreadsStore.set([{ ...owner, host: 'vm-host' }]);
    vi.mocked(workflow).mockImplementation((_tid, op, input) => {
      if (op !== 'resolved_decisions') return new Promise(() => {});
      return Promise.resolve((input as { host?: string }).host === 'local-host' ? [answered] : []);
    });
    vi.mocked(workflow).mockClear();
    posted.length = 0;
    await render([], 'remote-brief');
    await requestSync(watchFrame());
    expect(workflow).toHaveBeenCalledWith(owner.id, 'resolved_decisions', {
      brief: BRIEF_UUID,
      host: 'local-host',
    });
    expect(workflow).not.toHaveBeenCalledWith(owner.id, 'resolved_decisions', {
      brief: BRIEF_UUID,
      host: 'vm-host',
    });
    expect(lastSync()).toEqual([expect.objectContaining({ needId: named.id, state: 'answered' })]);
    peerThreadsStore.set([]);
    setHostsForTest({ self: { id: 'local-host', name: 'local' }, hosts: [] });
    vi.mocked(workflow).mockImplementation((_tid, op) =>
      op === 'resolved_decisions' ? Promise.resolve(resolved) : new Promise(() => {}),
    );

    // After a reload the card is gone from Needs you and no daemon returns it.
    // The brief registers the question its saved answer holds, so the host's
    // refusal of an answer given on the card still withdraws it in the brief.
    setComposeHosts(['local']);
    loadOutbox(
      [],
      [
        {
          id: 'refused-staff-answer',
          host: 'local',
          threadId: STAFF,
          question: 'staff-q-1',
          answers: { 'q-field-1': { selected: ['B: Full cutover now'], text: '' } },
          createdAt: '2026-12-09T22:00:00Z',
          failed: 'Question not found in this thread',
        },
      ],
    );
    resolved = [];
    posted.length = 0;
    await render([], 'refused');
    const refusedFrame = watchFrame();
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: refusedFrame.contentWindow,
          origin: 'null',
          data: { type: 'river-pilot.decisions.register', bindings: ['staff-q-1'] },
        }),
      );
    });
    await requestSync(refusedFrame);
    expect(lastSync()).toEqual([
      expect.objectContaining({ questionId: 'staff-q-1', state: 'withdrawn' }),
    ]);
    loadOutbox([], []);

    // A live item event on the staff thread resolves the open card in the
    // brief, even when the daemon's `resolved_decisions` predates `brief`.
    resolved = [];
    posted.length = 0;
    await render([named], 'peer');
    const peerFrame = watchFrame();
    await requestSync(peerFrame);
    await act(async () => {
      rowsStore.peer({
        threadId: STAFF,
        changed: false,
        event: {
          kind: 'item',
          threadId: STAFF,
          item: {
            ...named.question!,
            state: 'resolved',
            request: {
              ...named.question!.request!,
              questions: [
                {
                  ...named.question!.request!.questions![0],
                  answer: { selected: ['B: Full cutover now'], text: 'Answered on the card' },
                },
              ],
            },
          },
        },
      });
    });
    expect(lastSync()).toEqual([expect.objectContaining({ needId: named.id, state: 'answered' })]);

    // Send in the brief answers the card on the staff thread after the trusted
    // confirmation, without a chat message.
    posted.length = 0;
    await render([named], 'send');
    const sendFrame = watchFrame();
    const session = openedSessions[openedSessions.length - 1].session;
    sendFrame.focus();
    submitOutbox.mockClear();
    await act(async () => {
      deliverPagePreview({ kind: 'interact', session, at: Date.now() });
      window.dispatchEvent(
        new MessageEvent('message', {
          source: sendFrame.contentWindow,
          origin: 'null',
          data: {
            type: 'river-pilot.reply',
            action: 'send',
            nonce: 'rpb:staff-send:1',
            text: 'Option A: Canary rollout',
            data: sendMode,
          },
        }),
      );
    });
    expect(answerSpy).not.toHaveBeenCalled();
    const confirm = container.querySelector('.html-preview-decision-confirm');
    expect(confirm?.textContent).toContain('A (Recommended — lowest risk): Canary rollout');
    expect(confirm?.textContent).toContain('on Chief of Staff');
    await act(async () => {
      confirm!.querySelector<HTMLButtonElement>('button.primary')!.click();
    });
    expect(answerSpy).toHaveBeenCalledWith(STAFF, 'staff-q-1', {
      'q-field-1': { selected: ['A (Recommended — lowest risk): Canary rollout'], text: '' },
    });
    expect(submitOutbox).not.toHaveBeenCalled();
    expect(posted).toContainEqual(
      expect.objectContaining({
        type: 'river-pilot.ack',
        status: 'sent',
        nonce: 'rpb:staff-send:1',
      }),
    );
  });
});
