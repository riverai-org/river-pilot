// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import PlanEditor from '../src/PlanEditor';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => vi.fn()) }));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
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

it('updates aria-label in place without rebuilding CodeMirror or resetting edited content', async () => {
  const initialMarkdown = '# Original Markdown';
  const convertedHtml = '<!DOCTYPE html><html><body><h1>Converted HTML</h1></body></html>';
  const changes: string[] = [];

  await act(async () => {
    root.render(
      <PlanEditor
        initialValue={initialMarkdown}
        label="Brief Markdown"
        onChange={(text) => changes.push(text)}
      />,
    );
  });

  const cmContentBefore = container.querySelector<HTMLElement>('.cm-content')!;
  expect(cmContentBefore).not.toBeNull();
  expect(cmContentBefore.getAttribute('aria-label')).toBe('Brief Markdown');
  expect(cmContentBefore.textContent).toContain('# Original Markdown');

  // Simulate editing the live document to HTML and saving (which flips the
  // brief label from "Brief Markdown" to "Brief HTML" while `initialValue`
  // matches the newly saved HTML).
  await act(async () => {
    root.render(
      <PlanEditor
        initialValue={convertedHtml}
        label="Brief Markdown"
        onChange={(text) => changes.push(text)}
      />,
    );
  });
  expect(container.querySelector('.cm-content')?.textContent).toContain('Converted HTML');

  await act(async () => {
    root.render(
      <PlanEditor
        initialValue={convertedHtml}
        label="Brief HTML"
        onChange={(text) => changes.push(text)}
      />,
    );
  });

  const cmContentAfter = container.querySelector<HTMLElement>('.cm-content')!;
  expect(cmContentAfter).toBe(cmContentBefore);
  expect(cmContentAfter.getAttribute('aria-label')).toBe('Brief HTML');
  expect(cmContentAfter.textContent).toContain('Converted HTML');
  expect(cmContentAfter.textContent).not.toContain('Original Markdown');
});
