// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { ChangeSpec } from '@codemirror/state';
import { EditorView } from '@codemirror/view';
import { ensureSyntaxTree } from '@codemirror/language';
import { markdown, markdownLanguage } from '@codemirror/lang-markdown';
import { livePreview, type LivePreviewHost } from '../src/livePreview';
import { documentViewActions } from '../src/DocumentView';
import PlanEditor from '../src/PlanEditor';

const doc = [
  '# Release notes',
  '',
  'Ship **bold** work and read [the guide](docs/guide.md) or `run.sh`.',
  '',
  '- First',
  '  - Nested',
  '- [ ] Open task',
  '',
  '---',
  '',
  '```js',
  'const answer = 42;',
  '```',
  '',
  '| Rack | Result |',
  '| --- | --- |',
  '| r1 | held |',
  '',
  'Tail',
].join('\n');
const table = '| Rack | Result |\n| --- | --- |\n| r1 | held |';

let view: EditorView;
let host: LivePreviewHost & { blocks: Map<HTMLElement, string> };
beforeEach(() => {
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  // jsdom lays nothing out; CodeMirror measures text through ranges.
  Object.defineProperty(Range.prototype, 'getClientRects', {
    configurable: true,
    value: () => [],
  });
  const blocks = new Map<HTMLElement, string>();
  host = {
    blocks,
    render: (element, source) => void blocks.set(element, source),
    release: (element) => void blocks.delete(element),
    open: vi.fn(),
  };
  view = new EditorView({
    parent: document.body,
    doc,
    extensions: [markdown({ base: markdownLanguage }), livePreview(host)],
  });
  parsed();
});
afterEach(() => {
  view.destroy();
  document.body.replaceChildren();
  delete (Range.prototype as Partial<Range>).getClientRects;
  vi.unstubAllGlobals();
});

/**
 * Finishes parsing the document, as CodeMirror's idle-time work does after its
 * first 20 ms slice, so the preview shows its settled rendering.
 */
function parsed() {
  expect(ensureSyntaxTree(view.state, view.state.doc.length, 10_000)).not.toBeNull();
  view.dispatch({});
}

/** Changes the document and finishes parsing it, so the preview shows the change's settled rendering. */
function edit(changes: ChangeSpec) {
  view.dispatch({ changes });
  parsed();
}

const lineText = (text: string) =>
  [...view.contentDOM.querySelectorAll('.cm-line')]
    .find((line) => line.textContent?.includes(text))
    ?.textContent?.replaceAll('\u200b', '');

async function focus(anchor: number) {
  view.focus();
  view.dispatch({ selection: { anchor } });
  await vi.waitFor(() => expect(view.dom.classList).toContain('cm-focused'));
}

it('renders Markdown with its syntax hidden while the editor is not focused', () => {
  const content = view.contentDOM;
  expect(content.querySelector('.cm-lp-h1')?.textContent).toBe('Release notes');
  expect(lineText('Ship')).toBe('Ship bold work and read the guide or run.sh.');
  expect(content.querySelector('.cm-lp-link')?.getAttribute('data-href')).toBe('docs/guide.md');
  expect(content.querySelector('.cm-lp-inline-code')?.textContent).toBe('run.sh');
  expect(lineText('First')).toBe('First');
  expect(lineText('Nested')).toBe('Nested');
  expect(
    [...content.querySelectorAll<HTMLElement>('.cm-lp-bullet')].map(
      (bullet) => bullet.style.listStyleType,
    ),
  ).toEqual(['disc', 'circle', 'disc']);
  const task = content.querySelector<HTMLInputElement>('.cm-lp-task');
  expect(task?.checked).toBe(false);
  expect(lineText('Open task')).toBe(' Open task');
  expect(content.querySelector('.cm-lp-hr')).not.toBeNull();
  for (const fence of ['.cm-lp-code-first', '.cm-lp-code-last']) {
    expect(content.querySelector(fence)?.textContent).toBe('');
    expect(content.querySelector(fence)?.classList).toContain('cm-lp-fence');
  }
  expect([...host.blocks.values()]).toEqual([table]);
  expect(content.textContent).not.toContain('| Rack |');
});

it('renders the settled preview when the first parse runs out of time', () => {
  view.destroy();
  let now = Date.now();
  const clock = vi.spyOn(Date, 'now').mockImplementation(() => (now += 25));
  view = new EditorView({
    parent: document.body,
    doc,
    extensions: [markdown({ base: markdownLanguage }), livePreview(host)],
  });
  clock.mockRestore();
  parsed();
  expect(lineText('Ship')).toBe('Ship bold work and read the guide or run.sh.');
});

it('indents lists and spaces blocks as the preview does', async () => {
  const lines = [...view.contentDOM.querySelectorAll<HTMLElement>('.cm-lp-list')];
  expect(lines.map((line) => line.style.getPropertyValue('--lp-indent'))).toEqual([
    '40px',
    '80px',
    '40px',
  ]);
  const blanks = () => view.contentDOM.querySelectorAll('.cm-lp-blank').length;
  const blankLines = doc.split('\n').filter((line) => !line.trim()).length;
  expect(blanks()).toBe(blankLines);
  // Each gap takes the margins of the blocks around it: the one ending above, the one starting below.
  const margin = (line: HTMLElement, side: string) =>
    /--lp-(\w+)-/.exec(line.style.getPropertyValue(`--lp-${side}`))?.[1] ?? 'p';
  expect(
    [...view.contentDOM.querySelectorAll<HTMLElement>('.cm-lp-start, .cm-lp-blank')].map(
      (line) => `${margin(line, 'above')}/${margin(line, 'below')}`,
    ),
  ).toEqual(['p/h1', 'h1/p', 'p/block', 'block/rule', 'rule/block', 'block/block', 'block/p']);
  await focus(doc.indexOf('\n\n') + 1);
  expect(blanks()).toBe(blankLines - 1);
  edit({ from: doc.indexOf('const'), insert: '\n' });
  expect(blanks()).toBe(blankLines - 1);
});

it('spaces blocks without blank lines and headings in quotes as the preview does', () => {
  edit({
    from: 0,
    to: view.state.doc.length,
    insert:
      'Before\n## Heading\nAfter\n\n> ## Quoted\n\nTail\n```\ncode\n```\nEnd\n***\nRuled\n\n> Quote\n>\n> ## Inner\n\n    >\n\n## Coded\n\n> ***\n\nAfter',
  });
  const margin = (line: HTMLElement, side: string) =>
    /--lp-(\w+)-/.exec(line.style.getPropertyValue(`--lp-${side}`))?.[1] ?? 'p';
  expect(
    [...view.contentDOM.querySelectorAll<HTMLElement>('.cm-lp-gap, .cm-lp-blank')].map(
      (line) => `${line.textContent}:${margin(line, 'above')}/${margin(line, 'below')}`,
    ),
  ).toEqual([
    'Heading:p/h2',
    'After:h2/p',
    ':p/h2',
    ':h2/p',
    ':p/block',
    'End:block/p',
    ':p/rule',
    'Ruled:rule/p',
    ':p/block',
    ':p/h2',
    ':h2/block',
    ':block/h2',
    ':h2/block',
    ':block/p',
  ]);
});

it('shows the source of the element under the cursor', async () => {
  await focus(doc.indexOf('bold') + 1);
  expect(lineText('Ship')).toBe('Ship **bold** work and read the guide or run.sh.');
  expect(view.contentDOM.querySelector('.cm-lp-h1')?.textContent).toBe('Release notes');

  view.dispatch({ selection: { anchor: 3 } });
  expect(view.contentDOM.querySelector('.cm-lp-h1')?.textContent).toBe('# Release notes');
  expect(lineText('Ship')).toBe('Ship bold work and read the guide or run.sh.');

  view.dispatch({ selection: { anchor: doc.indexOf('Open task') } });
  expect(lineText('Open task')).toBe(' Open task');
  view.dispatch({ selection: { anchor: doc.indexOf('[ ]') + 1 } });
  expect(lineText('Open task')).toBe('[ ] Open task');
  view.dispatch({ selection: { anchor: doc.indexOf('- [ ]') } });
  expect(lineText('Open task')).toBe('-  Open task');
  const taskLine = [...view.contentDOM.querySelectorAll('.cm-line')].find((line) =>
    line.textContent?.includes('Open task'),
  )!;
  expect(taskLine.querySelector('.cm-lp-list-source')?.textContent).toBe('- ');
  expect(taskLine.querySelector('.cm-lp-task')).not.toBeNull();

  view.dispatch({ selection: { anchor: doc.indexOf('const') } });
  expect(view.contentDOM.querySelector('.cm-lp-code-first')?.textContent).toBe('```js');
  expect(view.contentDOM.querySelector('.cm-lp-code-last')?.textContent).toBe('```');

  view.dispatch({ selection: { anchor: doc.indexOf('r1') } });
  expect(host.blocks.size).toBe(0);
  expect(view.contentDOM.querySelectorAll('.cm-lp-table-source')).toHaveLength(3);

  view.contentDOM.blur();
  await vi.waitFor(() => expect(host.blocks.size).toBe(1));
  expect(lineText('Open task')).toBe(' Open task');
});

it('toggles a task from its checkbox', () => {
  view.contentDOM.querySelector<HTMLInputElement>('.cm-lp-task')!.click();
  expect(view.state.doc.toString()).toContain('- [x] Open task');
  expect(view.contentDOM.querySelector<HTMLInputElement>('.cm-lp-task')?.checked).toBe(true);
});

it('edits a rendered block from a click on it', () => {
  const [block] = host.blocks.keys();
  block.click();
  expect(view.state.selection.main.head).toBe(doc.indexOf(table));
  expect(host.blocks.size).toBe(0);
  expect(lineText('Rack')).toBe('| Rack | Result |');
});

it('opens a link on Command-click and leaves a plain click to the editor', () => {
  const link = view.contentDOM.querySelector<HTMLElement>('.cm-lp-link')!;
  link.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 }));
  expect(host.open).not.toHaveBeenCalled();
  link.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0, metaKey: true }));
  expect(host.open).toHaveBeenCalledWith('docs/guide.md', link);
});

it('renders a standalone image as a block and releases blocks with the editor', () => {
  edit({ from: doc.length, insert: '\n\n![Diagram](diagram.png)' });
  expect([...host.blocks.values()]).toEqual([table, '![Diagram](diagram.png)']);
  view.destroy();
  expect(host.blocks.size).toBe(0);
  view = new EditorView({ parent: document.body, doc });
});

it('offers the views other than the current one, without Live where it is unavailable', () => {
  const change = vi.fn();
  expect(documentViewActions('live', change).map((action) => action.label)).toEqual([
    'Open preview',
    'Open editor',
  ]);
  expect(documentViewActions('preview', change, false).map((action) => action.label)).toEqual([
    'Open editor',
  ]);
});

let root: Root;
it('renders a table block with the document Markdown renderer', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  const onChange = vi.fn();
  await act(async () => root.render(<PlanEditor initialValue={doc} onChange={onChange} live />));
  await vi.waitFor(() => expect(container.querySelector('.cm-lp-block table')).not.toBeNull());
  expect(container.querySelector('.cm-lp-block td')?.textContent).toBe('r1');
  expect(container.querySelector('.cm-editor')?.classList).toContain('cm-live-preview');

  await act(async () =>
    root.render(<PlanEditor initialValue={doc} onChange={onChange} live={false} />),
  );
  expect(container.querySelector('.cm-editor')?.classList).not.toContain('cm-live-preview');
  expect(container.querySelector('.cm-lp-block')).toBeNull();
  expect(container.querySelector('.cm-content')?.textContent).toContain('| r1 | held |');
  expect(onChange).not.toHaveBeenCalled();
  await act(async () => root.unmount());
});

it('hides a link destination that spans lines without replacing a line break', () => {
  edit({ from: doc.length, insert: '\n\n[spread](https://example.com\n  "Title")' });
  const link = [...view.contentDOM.querySelectorAll<HTMLElement>('.cm-lp-link')].at(-1);
  expect(link?.textContent).toBe('spread');
  expect(link?.dataset.href).toBe('https://example.com');
  expect(view.contentDOM.textContent).not.toContain('example.com');
});

it('opens a link destination as the preview resolves it', () => {
  edit({
    from: doc.length,
    insert: [
      '',
      '',
      '[angled](<https://angled.example/a b>) [full][Ref  Name] [collapsed][] [shortcut]',
      '[missing][nowhere]',
      '',
      '[ref name]: <https://ref.example>',
      '[collapsed]: https://collapsed.example',
      '[shortcut]: notes.md',
    ].join('\n'),
  });
  const links = [...view.contentDOM.querySelectorAll<HTMLElement>('.cm-lp-link')].slice(1);
  expect(links.map((link) => [link.textContent, link.dataset.href])).toEqual([
    ['angled', 'https://angled.example/a b'],
    ['full', 'https://ref.example'],
    ['collapsed', 'https://collapsed.example'],
    ['shortcut', 'notes.md'],
  ]);
  expect(lineText('missing')).toBe('[missing][nowhere]');
});

it('edits a rendered block clicked after the editor lost focus inside it', async () => {
  await focus(doc.indexOf('r1'));
  expect(host.blocks.size).toBe(0);
  view.contentDOM.blur();
  await vi.waitFor(() => expect(host.blocks.size).toBe(1));
  const [block] = host.blocks.keys();
  block.click();
  expect(view.state.selection.main.head).toBe(doc.indexOf(table));
  expect(view.hasFocus || document.activeElement === view.contentDOM).toBe(true);
  expect(lineText('Rack')).toBe('| Rack | Result |');
});

it('decodes link destinations as Markdown does', () => {
  edit({
    from: doc.length,
    insert:
      '\n\n[query](https://example.com/?a=1&amp;b=2) [file](notes\\_draft.md) [letter](https://example.com/&#x41;)',
  });
  const links = [...view.contentDOM.querySelectorAll<HTMLElement>('.cm-lp-link')].slice(1);
  expect(links.map((link) => link.dataset.href)).toEqual([
    'https://example.com/?a=1&b=2',
    'notes_draft.md',
    'https://example.com/A',
  ]);
});

it('renders blocks with the document link reference definitions', () => {
  edit({
    from: doc.length,
    insert: '\n\n![Diagram][diagram]\n\n[diagram]: diagram.png\n[guide]: docs/guide.md',
  });
  const definitions = '\n\n[diagram]: diagram.png\n\n[guide]: docs/guide.md';
  expect([...host.blocks.values()]).toEqual([
    table + definitions,
    '![Diagram][diagram]' + definitions,
  ]);
  const at = view.state.doc.toString().indexOf('diagram.png');
  edit({ from: at, to: at + 'diagram'.length, insert: 'chart' });
  expect([...host.blocks.values()].at(-1)).toBe(
    '![Diagram][diagram]\n\n[diagram]: chart.png\n\n[guide]: docs/guide.md',
  );
});
