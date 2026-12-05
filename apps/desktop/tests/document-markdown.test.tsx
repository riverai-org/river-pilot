// @vitest-environment jsdom
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { Root as MarkdownTree } from 'hast';
import { DocumentMarkdown } from '../src/DocumentMarkdown';
import { cachedDocumentMarkdown, parseDocumentMarkdown } from '../src/markdownParser';
import { parseMarkdownTree } from '../src/markdownTree';

vi.mock('../src/markdownParser', () => ({
  cachedDocumentMarkdown: vi.fn(),
  parseDocumentMarkdown: vi.fn(),
}));

let root: Root;
let container: HTMLDivElement;
let requests: {
  resolve(tree: MarkdownTree): void;
  reject(error: Error): void;
  active(): boolean;
}[];
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.clearAllMocks();
  requests = [];
  vi.mocked(parseDocumentMarkdown).mockImplementation(
    (_text, active) =>
      new Promise((resolve, reject) => {
        requests.push({ resolve, reject, active });
      }),
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('shows cold-render feedback and handles input before the worker responds', async () => {
  function Editor() {
    const [draft, setDraft] = useState('');
    return (
      <>
        <input
          aria-label="Draft"
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
        />
        <output>{draft.length}</output>
        <DocumentMarkdown text={'# Large plan\n\nStep\n\n'.repeat(1000)} />
      </>
    );
  }
  await act(async () => root.render(<Editor />));
  expect(requests).toHaveLength(1);
  expect(container.querySelector('[role="status"]')).not.toBeNull();
  expect(container.querySelector('[aria-busy="true"]')).not.toBeNull();
  expect(container.querySelector('h1')).toBeNull();
  await act(async () => {
    const input = container.querySelector('input')!;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      input,
      'Keep typing',
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(container.querySelector('output')!.textContent).toBe('11');
  await act(async () => requests[0].resolve(parseMarkdownTree('# Ready')));
  expect(container.querySelector('h1')).not.toBeNull();
  expect(container.querySelector('[role="status"]')).toBeNull();
  expect(container.querySelector('input')!.value).toBe('Keep typing');
});

it('keeps the previous preview during updates and ignores superseded worker results', async () => {
  await act(async () => root.render(<DocumentMarkdown text="# Initial" />));
  await act(async () => requests[0].resolve(parseMarkdownTree('# Initial')));
  const initial = container.querySelector('h1');
  await act(async () => root.render(<DocumentMarkdown text="# Superseded" />));
  await act(async () => root.render(<DocumentMarkdown text="# Latest" />));
  expect(container.querySelector('h1')).toBe(initial);
  expect(container.querySelector('[aria-busy="true"]')).not.toBeNull();
  expect(requests[1].active()).toBe(false);
  await act(async () => requests[2].resolve(parseMarkdownTree('# Latest\n\n## Detail')));
  expect(container.querySelector('h2')).not.toBeNull();
  const latest = container.querySelector('h1')!.textContent;
  await act(async () => requests[1].resolve(parseMarkdownTree('# Superseded')));
  expect(container.querySelector('h1')!.textContent).toBe(latest);
  expect(container.querySelector('[role="status"]')).toBeNull();
});

it('reports worker failure, preserves the loaded preview, and retries explicitly', async () => {
  await act(async () => root.render(<DocumentMarkdown text="# Initial" />));
  await act(async () => requests[0].resolve(parseMarkdownTree('# Initial')));
  await act(async () => root.render(<DocumentMarkdown text="# Updated" />));
  await act(async () => requests[1].reject(new Error('Worker stopped')));
  expect(container.querySelector('[role="alert"]')).not.toBeNull();
  expect(container.querySelector('h1')).not.toBeNull();
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[role="alert"] button')!.click(),
  );
  expect(requests).toHaveLength(3);
  expect(container.querySelector('[role="status"]')).not.toBeNull();
  await act(async () => requests[2].resolve(parseMarkdownTree('# Updated\n\n## Detail')));
  expect(container.querySelector('[role="alert"]')).toBeNull();
  expect(container.querySelector('h2')).not.toBeNull();
});

it('shows a cached preview immediately when reopening a document', async () => {
  vi.mocked(cachedDocumentMarkdown).mockReturnValueOnce(parseMarkdownTree('# Cached'));
  await act(async () => root.render(<DocumentMarkdown text="# Cached" />));
  expect(container.querySelector('h1')).not.toBeNull();
  expect(container.querySelector('[role="status"]')).toBeNull();
  expect(container.querySelector('[aria-busy="false"]')).not.toBeNull();
});

it('cancels queued parsing on unmount', async () => {
  await act(async () => root.render(<DocumentMarkdown text="# Plan" />));
  await act(async () => root.render(null));
  expect(requests[0].active()).toBe(false);
  await act(async () => requests[0].resolve(parseMarkdownTree('# Plan')));
  expect(container.childElementCount).toBe(0);
});
