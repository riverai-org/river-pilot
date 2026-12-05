// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ReadOutput } from '../src/ReadOutput';
import { ToolLine } from '../src/Trace';
import * as theme from '../src/editorTheme';
import type { Item } from '../src/types';

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it.each([
  ['example.ts', 'const value = "<script>unsafe</script>";'],
  ['example.rs', 'let value = "hello";'],
  ['example.py', 'return "hello"'],
])(
  'highlights %s without changing line numbers, source, or truncation notices',
  async (path, source) => {
    await theme.editorLanguage(path);
    const text = `90|${source}\n91|\n[... more lines; continue with offset 92 ...]`;
    await act(async () => root.render(<ReadOutput path={path} text={text} />));
    await act(async () => vi.dynamicImportSettled());
    const pre = container.querySelector('pre')!;
    expect(pre.textContent).toBe(text);
    expect(pre.querySelector('.tok-keyword')).not.toBeNull();
    expect(pre.querySelector('.tok-string')).not.toBeNull();
    expect(pre.querySelector('script')).toBeNull();
  },
);

it('preserves multiline token context across numbered lines', async () => {
  await theme.editorLanguage('file.ts');
  const text = '9|/* start\n10|const insideComment = true;\n11|*/\n12|const outside = false;';
  await act(async () => root.render(<ReadOutput path="file.ts" text={text} />));
  expect(container.querySelector('pre')!.textContent).toBe(text);
  expect(
    [...container.querySelectorAll('.tok-comment')].some((span) =>
      span.textContent?.includes('insideComment'),
    ),
  ).toBe(true);
  expect([...container.querySelectorAll('.tok-keyword')].map((span) => span.textContent)).toEqual([
    'const',
  ]);
});

it('keeps unknown files and read errors as plain text', async () => {
  const text = '1|<b>not markup</b>\n2|';
  await act(async () => root.render(<ReadOutput path="notes.unknown" text={text} />));
  expect(container.querySelector('pre')!.textContent).toBe(text);
  expect(container.querySelector('pre span')).toBeNull();
  await theme.editorLanguage('file.ts');
  await act(async () => root.render(<ReadOutput path="file.ts" text="Error: file not found" />));
  expect(container.querySelector('pre')!.textContent).toBe('Error: file not found');
  expect(container.querySelector('pre span')).toBeNull();
});

it('loads highlighting only after expanding the read tool', async () => {
  await theme.editorLanguage('file.ts');
  const load = vi.spyOn(theme, 'editorLanguage');
  const item: Item = {
    id: 'read',
    threadId: 'thread',
    kind: 'tool',
    state: 'complete',
    text: '',
    tool: { name: 'read_file', arguments: { path: 'file.ts' }, output: '1|const value = 42;' },
  };
  await act(async () => root.render(<ToolLine item={item} />));
  expect(load).not.toHaveBeenCalled();
  await act(async () => {
    const details = container.querySelector('details')!;
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
  });
  expect(load).toHaveBeenCalledWith('file.ts');
  expect(container.querySelector('.read-output .tok-number')!.textContent).toBe('42');
});
