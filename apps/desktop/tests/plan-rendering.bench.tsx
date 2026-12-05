// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { bench, vi } from 'vitest';
import { DocumentMarkdown } from '../src/DocumentMarkdown';
import { parseMarkdownTree } from '../src/markdownTree';
import { longPlanText } from './long-plan';

vi.mock('../src/markdownParser', () => ({
  cachedDocumentMarkdown: () => undefined,
  parseDocumentMarkdown: async (text: string, active: () => boolean) =>
    active() ? parseMarkdownTree(text) : undefined,
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: async (command: string, { cwd, path }: { cwd: string; path: string }) =>
    command === 'classify_path'
      ? { path: `${cwd}/${path}`, kind: 'file' }
      : { url: `data:image/png;base64,${btoa(cwd)}` },
}));

vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
vi.stubGlobal(
  'ResizeObserver',
  class {
    observe() {}
    disconnect() {}
  },
);
const container = document.createElement('div');
document.body.append(container);
const root = createRoot(container);
let key = 0;

bench('parses a long plan', () => {
  parseMarkdownTree(longPlanText);
});

bench('renders a long plan cold, parsing included', async () => {
  key++;
  await act(async () => root.render(<DocumentMarkdown key={key} text={longPlanText} />));
  if (container.querySelectorAll('h2').length !== 80)
    throw new Error('the plan rendered partially');
});
