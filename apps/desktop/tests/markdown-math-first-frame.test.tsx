// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Markdown } from '../src/Markdown';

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
  vi.unstubAllGlobals();
});

it('shows math as MathML from the first render, with no source placeholder to swap out', async () => {
  await act(async () =>
    root.render(
      <Markdown text={'Inline $a+b$, display \\[x^2\\] or $$y^2$$.\n\n$$\n\\frac{a}{b}\n$$'} />,
    ),
  );
  expect(container.querySelectorAll('math')).toHaveLength(4);
  expect(container.querySelector('code.language-math')).toBeNull();
  expect(container.querySelector('p pre')).toBeNull();
});
