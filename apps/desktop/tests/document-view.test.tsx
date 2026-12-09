// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it } from 'vitest';
import { documentViewActions, DocumentViewToggle, useDocumentView } from '../src/DocumentView';

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const KEY = 'river-pilot-file-view-test';

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  localStorage.clear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function View() {
  const [mode, setMode] = useDocumentView(KEY, 'preview');
  return (
    <div data-mode={mode}>
      <DocumentViewToggle mode={mode} onChange={setMode} />
    </div>
  );
}

const shown = () => container.querySelector('[data-mode]')!.getAttribute('data-mode');
const toggles = () => [...container.querySelectorAll('button')];

async function show() {
  await act(async () => root.render(<View />));
}

it('switches between Preview and Editor with one button, both ways, and remembers the choice', async () => {
  await show();
  expect(shown()).toBe('preview');
  expect(toggles()).toHaveLength(1);
  expect(toggles()[0].textContent).toBe('Editor');
  expect(toggles()[0].getAttribute('aria-label')).toBe('Open editor');
  expect(toggles()[0].title).not.toBe('');

  await act(async () => toggles()[0].click());
  expect(shown()).toBe('editor');
  expect(toggles()[0].textContent).toBe('Preview');
  expect(toggles()[0].getAttribute('aria-label')).toBe('Open preview');
  expect(localStorage.getItem(KEY)).toBe('editor');

  await act(async () => toggles()[0].click());
  expect(shown()).toBe('preview');
  expect(localStorage.getItem(KEY)).toBe('preview');
});

it('opens a stored Live view as Preview', async () => {
  localStorage.setItem(KEY, 'live');
  await show();
  expect(shown()).toBe('preview');
  expect(toggles().map((button) => button.textContent)).toEqual(['Editor']);
});

it('offers no Live view in the toggle or the tab menu', async () => {
  await show();
  expect(container.textContent).not.toMatch(/live/i);
  for (const mode of ['preview', 'editor'] as const) {
    const actions = documentViewActions(mode, () => {});
    expect(actions).toHaveLength(1);
    expect(actions[0].label).not.toMatch(/live/i);
  }
  expect(documentViewActions('preview', () => {})[0].label).toBe('Open editor');
  expect(documentViewActions('editor', () => {})[0].label).toBe('Open preview');
});
