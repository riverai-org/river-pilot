// @vitest-environment jsdom
import { readdirSync, readFileSync } from 'node:fs';
import { act, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import type { EditorView } from '@codemirror/view';
import { invoke } from '@tauri-apps/api/core';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { EditorFontSetting } from '../src/EditorFontSetting';
import { defaultEditorFont, editorFontFamily, useEditorFont } from '../src/editorFont';
import { useEditorTypography } from '../src/editorTypography';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const fail = vi.fn();
const measure = vi.fn();
const reset = vi.fn();

function OpenEditor() {
  const font = useEditorFont();
  const view = useRef({
    requestMeasure: measure,
    setState: reset,
    state: {},
    scrollSnapshot: vi.fn(),
    dispatch: vi.fn(),
  } as unknown as EditorView);
  useEditorTypography(view);
  return <div data-editor style={{ fontFamily: editorFontFamily(font) }} />;
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: vi.fn((key: string, value: string) => storage.set(key, value)),
    removeItem: vi.fn((key: string) => storage.delete(key)),
  });
  vi.mocked(invoke).mockResolvedValue(['Arial', 'Menlo', 'Test Mono']);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

async function render() {
  await act(async () =>
    root.render(
      <>
        <OpenEditor />
        <EditorFontSetting fail={fail} />
      </>,
    ),
  );
}

function picker() {
  return container.querySelector<HTMLSelectElement>('[aria-label="Editor font"]')!;
}

async function choose(font: string) {
  await act(async () => {
    picker().value = font;
    picker().dispatchEvent(new Event('change', { bubbles: true }));
  });
}

it('offers native font families and updates mounted editors without daemon configuration', async () => {
  await render();
  expect(invoke).toHaveBeenCalledExactlyOnceWith('installed_font_families');
  expect([...picker().options].map((option) => option.value)).toEqual([
    '',
    'Arial',
    'Menlo',
    'Test Mono',
  ]);
  expect(picker().value).toBe('');
  measure.mockClear();
  await choose('Test Mono');
  expect(localStorage.getItem('river-pilot-editor-font')).toBe('Test Mono');
  expect(container.querySelector<HTMLElement>('[data-editor]')!.style.fontFamily).toContain(
    'Test Mono',
  );
  expect(reset).toHaveBeenCalledOnce();
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(fail).not.toHaveBeenCalled();
});

it('restores the local choice after remount and can return to the default', async () => {
  await render();
  await choose('Menlo');
  await act(async () => root.unmount());
  root = createRoot(container);
  await render();
  expect(picker().value).toBe('Menlo');
  await choose('');
  expect(localStorage.getItem('river-pilot-editor-font')).toBeNull();
  expect(container.querySelector<HTMLElement>('[data-editor]')!.style.fontFamily).toBe(
    defaultEditorFont,
  );
});

it('keeps a saved, uninstalled family and its fallback until another font is chosen', async () => {
  localStorage.setItem('river-pilot-editor-font', 'Removed Font');
  await render();
  expect(picker().value).toBe('Removed Font');
  expect(editorFontFamily(picker().value)).toBe(`"Removed Font", ${defaultEditorFont}`);
  await choose('Menlo');
  expect(picker().value).toBe('Menlo');
  expect([...picker().options].some((option) => option.value === 'Removed Font')).toBe(false);
});

it('shows loading while font enumeration is pending, then offers the result', async () => {
  let complete!: (fonts: string[]) => void;
  vi.mocked(invoke).mockReturnValueOnce(new Promise((resolve) => (complete = resolve)));
  await render();
  expect(container.querySelector('[role="status"]')).not.toBeNull();
  expect(picker().value).toBe('');
  await act(async () => complete(['Local Mono']));
  expect(container.querySelector('[role="status"]')).toBeNull();
  await choose('Local Mono');
  expect(localStorage.getItem('river-pilot-editor-font')).toBe('Local Mono');
});

it('preserves the preference on enumeration failure and can retry', async () => {
  localStorage.setItem('river-pilot-editor-font', 'Menlo');
  vi.mocked(invoke).mockRejectedValueOnce(new Error('Unavailable'));
  await render();
  expect(container.querySelector('[role="alert"]')).not.toBeNull();
  expect(picker().value).toBe('Menlo');
  expect(localStorage.getItem('river-pilot-editor-font')).toBe('Menlo');
  await act(async () => container.querySelector<HTMLButtonElement>('button')!.click());
  expect(container.querySelector('[role="alert"]')).toBeNull();
  expect([...picker().options].map((option) => option.value)).toContain('Test Mono');
});

it('reports failed persistence without changing the saved font or mounted editor', async () => {
  await render();
  const error = new Error('Storage is full');
  vi.mocked(localStorage.setItem).mockImplementationOnce(() => {
    throw error;
  });
  measure.mockClear();
  await choose('Menlo');
  expect(fail).toHaveBeenCalledExactlyOnceWith(error);
  expect(picker().value).toBe('');
  expect(localStorage.getItem('river-pilot-editor-font')).toBeNull();
  expect(measure).not.toHaveBeenCalled();
  expect(reset).not.toHaveBeenCalled();
});

it('tracks storage updates from another window', async () => {
  await render();
  await act(async () => {
    localStorage.setItem('river-pilot-editor-font', 'Menlo');
    window.dispatchEvent(new Event('storage'));
  });
  expect(picker().value).toBe('Menlo');
});

it('quotes a font as one CSS family, escaping quotes, backslashes and line breaks', () => {
  expect(editorFontFamily('A, B')).toBe(`"A, B", ${defaultEditorFont}`);
  expect(editorFontFamily('A"B\\C\nD')).toBe(`"A\\22 B\\5c C\\a D", ${defaultEditorFont}`);
});

it('keeps defaultEditorFont aligned with --mono and avoids diverging inline mono stacks', () => {
  const srcDir = `${import.meta.dirname}/../src`;
  const styleCss = readFileSync(`${srcDir}/style.css`, 'utf8');
  const style = document.createElement('style');
  const monoProbe = document.createElement('span');
  style.textContent = styleCss;
  document.head.append(style);
  try {
    monoProbe.style.fontFamily = getComputedStyle(document.documentElement).getPropertyValue(
      '--mono',
    );
    expect(monoProbe.style.fontFamily).toBe(defaultEditorFont);
    const rootFont = getComputedStyle(document.documentElement).fontFamily;
    expect(rootFont).toContain('system-ui');
    expect(rootFont).toContain('Ubuntu Sans');
  } finally {
    style.remove();
  }
  for (const entry of readdirSync(srcDir)) {
    if (!entry.endsWith('.css')) continue;
    const css = readFileSync(`${srcDir}/${entry}`, 'utf8');
    const matches = css.match(/SFMono-Regular/g) ?? [];
    expect(matches.length, entry).toBe(entry === 'style.css' ? 1 : 0);
  }
});
