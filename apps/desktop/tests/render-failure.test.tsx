// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { RenderFailure, failureText, reportCarriedFailure } from '../src/RenderFailure';
import { reloadAfterSaving, reloadNow } from '../src/reload';
import { clearDebugErrors, debugErrors } from '../src/report';

const drafts = vi.hoisted(() => ({ flush: vi.fn(async () => {}) }));
vi.mock('../src/composerDrafts', () => ({ flushDrafts: () => drafts.flush() }));
vi.mock('../src/reload', async (original) => ({
  ...(await original<typeof import('../src/reload')>()),
  reloadNow: vi.fn(),
}));

let host: HTMLElement;
let root: Root;

function Broken(): never {
  throw new TypeError('rows is undefined');
}

function render(node: React.ReactNode) {
  act(() => root.render(node));
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // React logs every caught error; the report is what these tests read.
  vi.spyOn(console, 'error').mockImplementation(() => {});
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  drafts.flush.mockReset();
  drafts.flush.mockImplementation(async () => {});
  vi.mocked(reloadNow).mockClear();
  act(() => root.unmount());
  document.body.innerHTML = '';
  sessionStorage.clear();
  clearDebugErrors();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('keeps the rest of the window when one part fails, and reports the error with its components', () => {
  render(
    <>
      <RenderFailure part="thread">
        <Broken />
      </RenderFailure>
      <p>Thread list</p>
    </>,
  );
  expect(host.textContent).toContain('Thread list');
  expect(host.querySelector('.render-failure button')?.textContent).toBe('Reload');
  const reported = debugErrors().at(-1) ?? '';
  expect(reported).toContain('thread');
  expect(reported).toContain('rows is undefined');
  expect(reported).toContain('Broken');
  expect(sessionStorage.length).toBe(0);
});

it('shows the part again when its reset key changes', () => {
  render(
    <RenderFailure part="thread" resetKey="a">
      <Broken />
    </RenderFailure>,
  );
  expect(host.querySelector('.render-failure')).not.toBeNull();
  render(
    <RenderFailure part="thread" resetKey="b">
      <p>Another thread</p>
    </RenderFailure>,
  );
  expect(host.querySelector('.render-failure')).toBeNull();
  expect(host.textContent).toBe('Another thread');
});

it('gives the fallback the class of the part it replaces, so it keeps its place in the layout', () => {
  render(
    <RenderFailure part="workspace pane" className="document-pane">
      <Broken />
    </RenderFailure>,
  );
  expect(host.querySelector('.render-failure.document-pane')).not.toBeNull();
});

it('carries an error that took the whole window down to the next load, once', () => {
  render(
    <RenderFailure part="window" window>
      <Broken />
    </RenderFailure>,
  );
  clearDebugErrors();
  reportCarriedFailure(sessionStorage);
  expect(debugErrors().at(-1)).toContain('rows is undefined');
  clearDebugErrors();
  reportCarriedFailure(sessionStorage);
  expect(debugErrors()).toEqual([]);
});

it('names the innermost components first and keeps the report short', () => {
  const stack = Array.from(
    { length: 30 },
    (_, index) => `    at Component${index} (app.js:1)`,
  ).join('\n');
  const lines = failureText('thread', new TypeError('boom'), `\n${stack}`).split('\n');
  expect(lines[0]).toContain('TypeError: boom');
  expect(lines[1]).toContain('Component0');
  expect(lines.length).toBeLessThan(12);
});

async function settle() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

it('reloads only after a pending draft save finishes', async () => {
  let finish = () => {};
  drafts.flush.mockImplementation(() => new Promise<void>((resolve) => (finish = resolve)));
  const reload = vi.fn();
  const done = reloadAfterSaving(reload);
  await settle();
  expect(reload).not.toHaveBeenCalled();
  finish();
  await done;
  expect(reload).toHaveBeenCalledOnce();
});

it('keeps the window when saving drafts fails', async () => {
  drafts.flush.mockRejectedValue(new Error('disk full'));
  const reload = vi.fn();
  await expect(reloadAfterSaving(reload)).rejects.toThrow('disk full');
  expect(reload).not.toHaveBeenCalled();
});

it('asks before discarding drafts it could not save, and reloads only when told to', async () => {
  drafts.flush.mockRejectedValue(new Error('disk full'));
  render(
    <RenderFailure part="thread">
      <Broken />
    </RenderFailure>,
  );
  act(() => host.querySelector<HTMLButtonElement>('.render-failure button')!.click());
  await settle();
  expect(reloadNow).not.toHaveBeenCalled();
  const discard = host.querySelector<HTMLButtonElement>('.render-failure button')!;
  expect(discard.textContent).toContain('discard');
  act(() => discard.click());
  expect(reloadNow).toHaveBeenCalledOnce();
});

it('reloads from the fallback once drafts are saved', async () => {
  render(
    <RenderFailure part="thread">
      <Broken />
    </RenderFailure>,
  );
  act(() => host.querySelector<HTMLButtonElement>('.render-failure button')!.click());
  await settle();
  expect(drafts.flush).toHaveBeenCalled();
  expect(reloadNow).toHaveBeenCalledOnce();
});
